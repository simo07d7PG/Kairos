//! `kairos auth`: manages the stored Claude API key.

use clap::Subcommand;
use kairos_core::secrets;

#[derive(Debug, Subcommand)]
pub enum AuthCommand {
    /// Save the API key in Windows Credential Manager (typed input is hidden).
    Set,
    /// Show where the API key is found, without showing the key.
    Status,
    /// Remove the stored API key.
    Clear,
}

pub fn run(command: AuthCommand) -> anyhow::Result<()> {
    match command {
        AuthCommand::Set => {
            if !secrets::store_supported() {
                anyhow::bail!(
                    "storing the key is only supported on Windows; set ANTHROPIC_API_KEY instead"
                );
            }
            let key = rpassword::prompt_password("Anthropic API key: ")?;
            secrets::save_api_key(&key).map_err(anyhow::Error::msg)?;
            println!("Saved to Windows Credential Manager.");
            if std::env::var_os(secrets::API_KEY_ENV).is_some() {
                println!("Note: ANTHROPIC_API_KEY is also set and takes precedence.");
            }
        }
        AuthCommand::Status => match secrets::api_key() {
            Some((_, source)) => println!("API key found in {source}."),
            None => println!("No API key found."),
        },
        AuthCommand::Clear => {
            if secrets::delete_api_key().map_err(anyhow::Error::msg)? {
                println!("Removed the stored API key.");
            } else {
                println!("No stored API key to remove.");
            }
        }
    }
    Ok(())
}
