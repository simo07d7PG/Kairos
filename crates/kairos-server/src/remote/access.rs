//! What a remote device may do. One table lists every route of the API and says whether a
//! paired device may use it; a route that is not in the table is refused to remote devices.
//! The PC (loopback listener, access token) is not affected by this table.

use axum::{
    extract::{MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::Response,
};

use crate::{AppState, error};

/// A paired device making the request. Only the remote listener's gate inserts this, after
/// it has checked the device's token; requests cannot arrive carrying one.
#[derive(Debug, Clone)]
pub(crate) struct RemoteCaller {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) addr: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reach {
    /// Only the PC itself.
    Pc,
    /// Paired devices too (some with limits their handler enforces).
    Remote,
}

pub(crate) struct Rule {
    pub(crate) method: &'static str,
    /// As the router names it, with `{param}` placeholders.
    pub(crate) path: &'static str,
    pub(crate) reach: Reach,
    /// What the audit log calls a successful request to this route; none for reads.
    pub(crate) audit: Option<&'static str>,
}

const fn pc(method: &'static str, path: &'static str) -> Rule {
    Rule { method, path, reach: Reach::Pc, audit: None }
}

const fn read(path: &'static str) -> Rule {
    Rule { method: "GET", path, reach: Reach::Remote, audit: None }
}

const fn act(method: &'static str, path: &'static str, audit: &'static str) -> Rule {
    Rule { method, path, reach: Reach::Remote, audit: Some(audit) }
}

/// Every route of `router()`, classified. A test compares this list with the router's source.
pub(crate) const RULES: &[Rule] = &[
    // Reading and working with conversations.
    read("/api/info"),
    read("/api/tasks"),
    act("POST", "/api/tasks", "task_start"),
    read("/api/tasks/{id}"),
    read("/api/tasks/{id}/events"),
    act("POST", "/api/tasks/{id}/stop", "stop"),
    act("POST", "/api/tasks/{id}/resume", "resume"),
    act("POST", "/api/tasks/{id}/messages", "message"),
    act("DELETE", "/api/tasks/{id}/messages/{message}", "cancel_message"),
    // The handler records this itself: what was decided is in the body.
    Rule {
        method: "POST",
        path: "/api/tasks/{id}/approvals/{request}",
        reach: Reach::Remote,
        audit: None,
    },
    act("POST", "/api/tasks/{id}/answers/{request}", "answer"),
    read("/api/search"),
    read("/api/projects"),
    read("/api/tasks/{id}/attachments/{name}"),
    read("/api/tasks/{id}/screens/{name}"),
    read("/api/tasks/{id}/file"),
    act("POST", "/api/uploads", "upload"),
    // The backlog: view, answer a question, dismiss.
    read("/api/backlog"),
    act("PATCH", "/api/backlog/{id}", "backlog_dismiss"),
    act("POST", "/api/backlog/{id}/answer", "backlog_answer"),
    // A device can sign itself out.
    act("POST", "/api/remote/sign-out", "sign_out"),
    // Everything below is for the PC alone.
    pc("GET", "/api/security"),
    pc("GET", "/api/security/changes/{id}"),
    pc("POST", "/api/security/changes/{id}/resolve"),
    pc("GET", "/api/skills"),
    pc("GET", "/api/skills/{name}"),
    pc("PUT", "/api/skills/{name}"),
    pc("DELETE", "/api/skills/{name}"),
    pc("GET", "/api/skills/{name}/file"),
    pc("POST", "/api/skills/{name}/rename"),
    pc("GET", "/api/skills/{name}/history"),
    pc("GET", "/api/skills/{name}/version"),
    pc("POST", "/api/skills/{name}/restore"),
    pc("GET", "/api/deleted-skills"),
    pc("GET", "/api/skill-exchange/export"),
    pc("POST", "/api/skill-exchange/preview"),
    pc("POST", "/api/skill-exchange/import"),
    pc("GET", "/api/memory"),
    pc("GET", "/api/memory/file"),
    pc("PUT", "/api/memory/file"),
    pc("DELETE", "/api/memory/file"),
    pc("POST", "/api/memory/rename"),
    pc("GET", "/api/memory/history"),
    pc("GET", "/api/memory/version"),
    pc("POST", "/api/memory/restore"),
    pc("GET", "/api/usage"),
    pc("GET", "/api/rules"),
    pc("DELETE", "/api/rules/{id}"),
    pc("GET", "/api/config"),
    pc("PUT", "/api/config"),
    pc("GET", "/api/connections"),
    pc("POST", "/api/connections"),
    pc("GET", "/api/connections/recommended"),
    pc("PUT", "/api/connections/{name}"),
    pc("PATCH", "/api/connections/{name}"),
    pc("DELETE", "/api/connections/{name}"),
    pc("GET", "/api/connections/{name}/tools"),
    pc("POST", "/api/connections/{name}/reconnect"),
    pc("POST", "/api/connections/{name}/login"),
    pc("POST", "/api/connections/{name}/login/cancel"),
    pc("POST", "/api/connections/{name}/logout"),
    pc("GET", "/api/update"),
    pc("POST", "/api/update/check"),
    pc("POST", "/api/update/open"),
    pc("POST", "/api/app/quit"),
    pc("POST", "/api/app/quick/close"),
    pc("POST", "/api/app/quick/hold"),
    pc("POST", "/api/app/test-notification"),
    pc("POST", "/api/app/dictation"),
    pc("GET", "/api/schedules"),
    pc("POST", "/api/schedules"),
    pc("PATCH", "/api/schedules/{id}"),
    pc("DELETE", "/api/schedules/{id}"),
    pc("POST", "/api/schedules/{id}/run"),
    pc("POST", "/api/backlog"),
    pc("DELETE", "/api/backlog/{id}"),
    pc("POST", "/api/backlog/{id}/start"),
    pc("POST", "/api/backlog/{id}/move"),
    pc("GET", "/api/watchers"),
    pc("POST", "/api/watchers"),
    pc("PATCH", "/api/watchers/{id}"),
    pc("DELETE", "/api/watchers/{id}"),
    pc("POST", "/api/watchers/{id}/run"),
    pc("GET", "/api/watchers/{id}/runs"),
    pc("GET", "/api/proactive"),
    pc("POST", "/api/proactive/tick"),
    pc("POST", "/api/proactive/briefing"),
    pc("GET", "/api/proactive/history/{kind}"),
    pc("PUT", "/api/presence"),
    pc("GET", "/api/notable"),
    pc("PUT", "/api/key"),
    pc("DELETE", "/api/key"),
    pc("PATCH", "/api/tasks/{id}"),
    pc("DELETE", "/api/tasks/{id}"),
    pc("POST", "/api/tasks/{id}/regenerate"),
    pc("POST", "/api/tasks/{id}/edit"),
    pc("POST", "/api/projects"),
    pc("PATCH", "/api/projects/{id}"),
    pc("DELETE", "/api/projects/{id}"),
    pc("POST", "/api/tasks/{id}/open"),
    pc("POST", "/api/dialogs/folder"),
    // Managing remote access itself.
    pc("GET", "/api/remote"),
    pc("PUT", "/api/remote/settings"),
    pc("POST", "/api/remote/pairing"),
    pc("DELETE", "/api/remote/pairing"),
    pc("PATCH", "/api/remote/devices/{id}"),
    pc("DELETE", "/api/remote/devices/{id}"),
    pc("DELETE", "/api/remote/devices"),
    pc("POST", "/api/remote/certificate/rotate"),
];

/// The rule for a request, if the table has one.
pub(crate) fn rule_for(method: &Method, path: &str) -> Option<&'static Rule> {
    RULES.iter().find(|rule| rule.method == method.as_str() && rule.path == path)
}

/// Whether remote devices may make this request at all.
#[cfg(test)]
pub(crate) fn remote_allowed(method: &Method, path: &str) -> bool {
    rule_for(method, path).is_some_and(|rule| rule.reach == Reach::Remote)
}

/// The refusal a remote device gets for a route it may not use.
pub(crate) fn pc_only_response() -> Response {
    error(
        StatusCode::FORBIDDEN,
        "이 기능은 PC에서만 쓸 수 있습니다. 휴대폰에서는 대화 보기, 업무 맡기기, 승인, 중단만 할 수 있습니다.",
    )
}

/// Route layer of the API: refuses remote devices everything the table does not allow, and
/// writes the audit entry for what they did. Runs after routing, so it sees the route's
/// pattern rather than the concrete path.
pub(crate) async fn require_capability(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let Some(caller) = request.extensions().get::<RemoteCaller>().cloned() else {
        return next.run(request).await;
    };
    let route = request.extensions().get::<MatchedPath>().map(|path| path.as_str().to_owned());
    let rule = route.as_deref().and_then(|path| rule_for(request.method(), path));
    let Some(rule) = rule.filter(|rule| rule.reach == Reach::Remote) else {
        return pc_only_response();
    };
    let detail = request.uri().path().trim_start_matches("/api/").to_owned();
    let response = next.run(request).await;
    if let Some(action) = rule.audit
        && response.status().is_success()
    {
        state.remote().record(&caller, action, &detail);
    }
    response
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    /// The (method, path) pairs `router()` registers, read from its source text. A route that
    /// is added without a line in [`RULES`] fails this test, and is refused to remote devices
    /// until it is classified.
    fn routes_in_router_source() -> BTreeSet<(String, String)> {
        let source = include_str!("../lib.rs");
        let start = source.find("pub fn router(").expect("router fn");
        // The `/api` routes end where the top-level router (health check, page) begins.
        let end = start + source[start..].find("Router::new().route(\"/healthz\"").expect("end");
        let body = &source[start..end];
        let mut found = BTreeSet::new();
        let mut rest = body;
        while let Some(at) = rest.find(".route(") {
            rest = &rest[at + ".route(".len()..];
            // The call's text, up to its closing parenthesis.
            let mut depth = 1;
            let mut stop = rest.len();
            for (index, c) in rest.char_indices() {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            stop = index;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let call = &rest[..stop];
            let quote = call.find('"').expect("a path literal");
            let close = quote + 1 + call[quote + 1..].find('"').expect("closing quote");
            let path = format!("/api{}", &call[quote + 1..close]);
            let handlers = &call[close + 1..];
            for (verb, method) in [
                ("get", "GET"),
                ("post", "POST"),
                ("put", "PUT"),
                ("patch", "PATCH"),
                ("delete", "DELETE"),
            ] {
                let needle = format!("{verb}(");
                let mut from = 0;
                while let Some(position) = handlers[from..].find(&needle) {
                    let index = from + position;
                    let before = handlers[..index].chars().next_back();
                    if before.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
                        found.insert((method.to_owned(), path.clone()));
                    }
                    from = index + needle.len();
                }
            }
            rest = &rest[stop..];
        }
        found
    }

    #[test]
    fn every_route_of_the_router_is_classified_and_nothing_else_is() {
        let in_router = routes_in_router_source();
        assert!(in_router.len() > 100, "the scan found {} routes", in_router.len());
        let in_table: BTreeSet<(String, String)> =
            RULES.iter().map(|rule| (rule.method.to_owned(), rule.path.to_owned())).collect();
        assert_eq!(in_table.len(), RULES.len(), "a route is listed twice");
        let unclassified: Vec<_> = in_router.difference(&in_table).collect();
        assert!(unclassified.is_empty(), "routes without an access rule: {unclassified:?}");
        let stale: Vec<_> = in_table.difference(&in_router).collect();
        assert!(stale.is_empty(), "rules for routes that do not exist: {stale:?}");
    }

    #[test]
    fn a_route_the_table_does_not_know_is_refused_to_remote_devices() {
        assert!(!remote_allowed(&Method::GET, "/api/brand-new"));
        assert!(!remote_allowed(&Method::POST, "/api/tasks/{id}/something-new"));
        // A known path with a method that is not listed is refused too.
        assert!(!remote_allowed(&Method::DELETE, "/api/tasks"));
        assert!(!remote_allowed(&Method::PUT, "/api/info"));
    }

    #[test]
    fn what_a_phone_may_do_is_the_small_list_in_the_plan() {
        let allowed = |method: Method, path: &str| remote_allowed(&method, path);
        for (method, path) in [
            (Method::GET, "/api/tasks"),
            (Method::POST, "/api/tasks"),
            (Method::GET, "/api/search"),
            (Method::POST, "/api/tasks/{id}/messages"),
            (Method::POST, "/api/tasks/{id}/approvals/{request}"),
            (Method::POST, "/api/tasks/{id}/answers/{request}"),
            (Method::POST, "/api/tasks/{id}/stop"),
            (Method::GET, "/api/backlog"),
            (Method::GET, "/api/tasks/{id}/file"),
            (Method::POST, "/api/uploads"),
        ] {
            assert!(allowed(method.clone(), path), "{method} {path}");
        }
        for (method, path) in [
            (Method::PUT, "/api/config"),
            (Method::GET, "/api/config"),
            (Method::PUT, "/api/key"),
            (Method::POST, "/api/connections"),
            (Method::DELETE, "/api/rules/{id}"),
            (Method::POST, "/api/security/changes/{id}/resolve"),
            (Method::PUT, "/api/memory/file"),
            (Method::PUT, "/api/skills/{name}"),
            (Method::POST, "/api/schedules"),
            (Method::POST, "/api/watchers"),
            (Method::POST, "/api/proactive/tick"),
            (Method::POST, "/api/dialogs/folder"),
            (Method::POST, "/api/tasks/{id}/open"),
            (Method::POST, "/api/app/quit"),
            (Method::POST, "/api/remote/pairing"),
            (Method::PUT, "/api/remote/settings"),
            (Method::DELETE, "/api/remote/devices"),
            (Method::PATCH, "/api/tasks/{id}"),
            (Method::DELETE, "/api/tasks/{id}"),
        ] {
            assert!(!allowed(method.clone(), path), "{method} {path}");
        }
    }
}
