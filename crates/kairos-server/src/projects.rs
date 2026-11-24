//! Projects: named groups of conversations with an optional default working
//! folder and instructions for the assistant. Stored as `projects.json` in
//! the data directory.

use std::{
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use kairos_core::prompt::MAX_PROJECT_INSTRUCTIONS_CHARS;
use serde::{Deserialize, Serialize};

pub const FILE: &str = "projects.json";
const MAX_PROJECTS: usize = 100;
const MAX_NAME_CHARS: usize = 60;
const MAX_FOLDER_CHARS: usize = 500;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// Folder new conversations in this project start in.
    #[serde(default)]
    pub workdir: Option<String>,
    /// Written by the user; added to the system prompt of tasks started in the project.
    #[serde(default)]
    pub instructions: String,
    pub created_at: String,
}

/// Fields of a project to create or change. Absent fields stay as they are;
/// an empty `workdir` clears the folder.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ProjectBody {
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub name: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub workdir: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub instructions: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct Stored {
    #[serde(default)]
    projects: Vec<Project>,
}

pub struct ProjectStore {
    path: PathBuf,
    projects: Mutex<Vec<Project>>,
}

/// Why a project request was refused (the message is shown to the user).
#[derive(Debug, PartialEq, Eq)]
pub enum ProjectError {
    NotFound,
    Invalid(String),
    Io(String),
}

impl ProjectStore {
    pub fn load(dir: &Path) -> Self {
        let path = dir.join(FILE);
        let projects = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Stored>(&text).ok())
            .map(|stored| stored.projects)
            .unwrap_or_default();
        Self { path, projects: Mutex::new(projects) }
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Project>> {
        self.projects.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn list(&self) -> Vec<Project> {
        self.lock().clone()
    }

    pub fn get(&self, id: &str) -> Option<Project> {
        self.lock().iter().find(|project| project.id == id).cloned()
    }

    pub fn create(&self, body: ProjectBody) -> Result<Project, ProjectError> {
        let name = clean_name(body.name.as_deref().unwrap_or(""))?;
        let workdir = clean_folder(body.workdir.as_deref())?;
        let instructions = clean_instructions(body.instructions.as_deref().unwrap_or(""))?;
        let mut projects = self.lock();
        if projects.len() >= MAX_PROJECTS {
            return Err(ProjectError::Invalid(format!(
                "프로젝트는 {MAX_PROJECTS}개까지 만들 수 있습니다."
            )));
        }
        let now = chrono::Local::now();
        let mut number = projects.len() + 1;
        let id = loop {
            let id = format!("p{}-{number:03}", now.format("%Y%m%d%H%M%S"));
            if !projects.iter().any(|project| project.id == id) {
                break id;
            }
            number += 1;
        };
        let project = Project { id, name, workdir, instructions, created_at: now.to_rfc3339() };
        projects.push(project.clone());
        self.save(&projects)?;
        Ok(project)
    }

    pub fn update(&self, id: &str, body: ProjectBody) -> Result<Project, ProjectError> {
        let mut projects = self.lock();
        let position =
            projects.iter().position(|project| project.id == id).ok_or(ProjectError::NotFound)?;
        let mut next = projects[position].clone();
        if let Some(name) = &body.name {
            next.name = clean_name(name)?;
        }
        if body.workdir.is_some() {
            next.workdir = clean_folder(body.workdir.as_deref())?;
        }
        if let Some(instructions) = &body.instructions {
            next.instructions = clean_instructions(instructions)?;
        }
        projects[position] = next.clone();
        self.save(&projects)?;
        Ok(next)
    }

    pub fn delete(&self, id: &str) -> Result<(), ProjectError> {
        let mut projects = self.lock();
        let position =
            projects.iter().position(|project| project.id == id).ok_or(ProjectError::NotFound)?;
        projects.remove(position);
        self.save(&projects)
    }

    fn save(&self, projects: &[Project]) -> Result<(), ProjectError> {
        let stored = Stored { projects: projects.to_vec() };
        crate::tasks::write_atomic(&self.path, &stored)
            .map_err(|error| ProjectError::Io(format!("프로젝트를 저장하지 못했습니다: {error}")))
    }
}

fn clean_name(name: &str) -> Result<String, ProjectError> {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.is_empty() {
        return Err(ProjectError::Invalid("프로젝트 이름을 입력하세요.".to_owned()));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(ProjectError::Invalid(format!(
            "프로젝트 이름은 {MAX_NAME_CHARS}자까지 쓸 수 있습니다."
        )));
    }
    Ok(name)
}

fn clean_folder(folder: Option<&str>) -> Result<Option<String>, ProjectError> {
    let folder = folder.map(str::trim).filter(|folder| !folder.is_empty());
    match folder {
        Some(folder) if folder.chars().count() > MAX_FOLDER_CHARS => {
            Err(ProjectError::Invalid("폴더 경로가 너무 깁니다.".to_owned()))
        }
        other => Ok(other.map(str::to_owned)),
    }
}

fn clean_instructions(text: &str) -> Result<String, ProjectError> {
    let text = text.trim();
    if text.chars().count() > MAX_PROJECT_INSTRUCTIONS_CHARS {
        return Err(ProjectError::Invalid(format!(
            "프로젝트 지침은 {MAX_PROJECT_INSTRUCTIONS_CHARS}자까지 쓸 수 있습니다."
        )));
    }
    Ok(text.to_owned())
}
