use super::{Status, Task, team};
use crate::v2::desktop::appearance::{self, ACCENT, ERROR, SUCCESS, WARNING};
use eframe::egui;
use serde_json::Value;
use std::collections::HashMap;

pub(super) fn blockers(task: &Task, statuses: &HashMap<i64, Status>) -> Vec<(i64, Option<Status>)> {
    task.depends_on
        .iter()
        .filter_map(|&id| {
            let status = statuses.get(&id).copied();
            (status != Some(Status::Done)).then_some((id, status))
        })
        .collect()
}

pub(super) fn priority(status: Status, blocked: bool) -> u8 {
    match status {
        Status::Review => 0,
        Status::Claimed => 1,
        Status::Open if !blocked => 2,
        Status::Open => 3,
        Status::Done | Status::Cancelled => 4,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Check {
    Passed,
    Failed,
    Unknown,
    Unbound,
    OtherCommit,
}

fn check_evidence<'a>(
    record: Option<&'a Value>,
    reviewed: Option<&str>,
) -> (Check, Option<&'a str>) {
    let Some(record) = record else {
        return (Check::Unknown, None);
    };
    let head = record["head"].as_str().filter(|head| {
        matches!(head.len(), 40 | 64)
            && head
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    });
    let (Some(head), Some(passed)) = (head, record["passed"].as_bool()) else {
        return (Check::Unknown, None);
    };
    let verdict = match record["clean"].as_bool() {
        Some(false) => Check::Unbound,
        None => Check::Unknown,
        Some(true) if reviewed.is_some_and(|commit| commit != head) => Check::OtherCommit,
        Some(true) if passed => Check::Passed,
        Some(true) => Check::Failed,
    };
    (verdict, Some(head))
}

pub(super) fn model_label(member: &team::Member) -> Option<String> {
    let model = member.model.as_str();
    let known_family = match member.provider {
        team::Provider::Local => return Some("Local GGUF (path hidden)".into()),
        team::Provider::Codex => {
            model
                .strip_prefix("gpt-")
                .is_some_and(|suffix| suffix.as_bytes().first().is_some_and(u8::is_ascii_digit))
                || ["o1", "o3", "o4"].into_iter().any(|id| {
                    model == id
                        || model
                            .strip_prefix(id)
                            .is_some_and(|suffix| suffix.starts_with('-'))
                })
        }
        team::Provider::Claude => {
            model.starts_with("claude-")
                && model
                    .split('-')
                    .any(|part| matches!(part, "opus" | "sonnet" | "haiku"))
        }
    };
    (known_family
        && (3..=64).contains(&model.len())
        && model
            .split(['-', '.'])
            .all(|part| !part.is_empty() && part.len() <= 20)
        && model
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'.')))
    .then(|| model.to_owned())
}

pub(super) fn running_model<'a>(
    task: &Task,
    models: &'a HashMap<String, String>,
    events: &[team::Event],
) -> Option<&'a str> {
    let owner = task.owner.as_deref()?;
    let latest = events
        .iter()
        .rev()
        .find(|event| event.task == Some(task.id))?;
    if task.status == Status::Claimed && latest.state == "working" && latest.agent == owner {
        models.get(owner).map(String::as_str)
    } else {
        None
    }
}

pub(super) fn metadata(
    ui: &mut egui::Ui,
    task: &Task,
    blockers: &[(i64, Option<Status>)],
    model: Option<&str>,
    reviewed: Option<&str>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.strong(format!("#{} {}", task.id, task.title));
        let (label, color) = match task.status {
            Status::Open if !blockers.is_empty() => ("Blocked", WARNING),
            Status::Open => ("Queued", ACCENT),
            Status::Claimed => ("In progress", ACCENT),
            Status::Review => ("Ready for review", WARNING),
            Status::Done => ("Landed", SUCCESS),
            Status::Cancelled => ("Cancelled", WARNING),
        };
        appearance::chip(ui, label, color);
    });
    if !blockers.is_empty() && !matches!(task.status, Status::Done | Status::Cancelled) {
        let list = blockers
            .iter()
            .map(|(id, state)| {
                let state = match state {
                    Some(Status::Cancelled) => "cancelled",
                    Some(Status::Review) => "awaiting review",
                    Some(Status::Claimed) => "in progress",
                    Some(Status::Open) => "queued",
                    Some(Status::Done) => "landed",
                    None => "unknown",
                };
                format!("#{id} ({state})")
            })
            .collect::<Vec<_>>()
            .join(", ");
        appearance::muted(ui, format!("Waiting for {list}"));
    }
    ui.horizontal_wrapped(|ui| {
        appearance::muted(
            ui,
            format!("Worker: {}", task.owner.as_deref().unwrap_or("Unassigned")),
        );
        if task.owner.is_some() {
            appearance::muted(
                ui,
                format!("Configured model: {}", model.unwrap_or("Unknown")),
            );
        }
    });
    let (verdict, head) = check_evidence(task.check.as_ref(), reviewed);
    ui.horizontal_wrapped(|ui| {
        let (label, color) = match verdict {
            Check::Passed => ("Recorded check: passed", SUCCESS),
            Check::Failed => ("Recorded check: failed", ERROR),
            Check::Unknown => ("Check: unknown", ACCENT),
            Check::Unbound => ("Check: not bound to a clean commit", WARNING),
            Check::OtherCommit => ("Check: for a different commit", WARNING),
        };
        appearance::chip(ui, label, color);
        if let Some(head) = head {
            ui.label(egui::RichText::new(head).monospace())
                .on_hover_text("Commit recorded by the last check, not a live branch lookup");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn task(status: Status) -> Task {
        Task {
            id: 8,
            title: "Test assignment".into(),
            description: String::new(),
            status,
            owner: Some("worker".into()),
            created_by: "owner".into(),
            depends_on: vec![1, 2, 3, 4],
            branch: None,
            worktree: None,
            summary: String::new(),
            check: None,
        }
    }

    #[test]
    fn only_landed_dependencies_are_satisfied() {
        let task = task(Status::Open);
        let statuses = HashMap::from([
            (1, Status::Done),
            (2, Status::Cancelled),
            (3, Status::Review),
        ]);
        assert_eq!(
            blockers(&task, &statuses),
            vec![
                (2, Some(Status::Cancelled)),
                (3, Some(Status::Review)),
                (4, None)
            ]
        );
        assert!(priority(Status::Review, false) < priority(Status::Open, false));
        assert!(priority(Status::Open, false) < priority(Status::Open, true));
    }

    #[test]
    fn check_verdict_requires_matching_commit_and_clean_snapshot() {
        let check =
            |passed: bool, clean: bool| json!({"head": HEAD, "passed": passed, "clean": clean});
        assert_eq!(
            check_evidence(Some(&check(true, true)), Some(HEAD)),
            (Check::Passed, Some(HEAD))
        );
        assert_eq!(
            check_evidence(Some(&check(false, true)), None),
            (Check::Failed, Some(HEAD))
        );
        assert_eq!(
            check_evidence(Some(&check(true, false)), Some(HEAD)),
            (Check::Unbound, Some(HEAD))
        );
        assert_eq!(
            check_evidence(Some(&check(true, true)), Some("a newer commit")),
            (Check::OtherCommit, Some(HEAD))
        );
        assert_eq!(
            check_evidence(
                Some(&json!({"head": "invalid", "passed": true, "clean": true})),
                None
            ),
            (Check::Unknown, None)
        );
        assert_eq!(check_evidence(None, None), (Check::Unknown, None));
    }

    #[test]
    fn model_labels_are_current_assignment_metadata_not_logs_or_paths() {
        let make = |provider, model: &str| team::Member {
            name: "worker".into(),
            provider,
            executable: "unused".into(),
            model: model.into(),
            reasoning: String::new(),
        };
        assert_eq!(
            model_label(&make(team::Provider::Codex, "gpt-6.2")).as_deref(),
            Some("gpt-6.2")
        );
        assert_eq!(
            model_label(&make(team::Provider::Claude, "token@example.invalid")),
            None
        );
        assert_eq!(
            model_label(&make(team::Provider::Local, "/private/names/demo.gguf")).as_deref(),
            Some("Local GGUF (path hidden)")
        );
        let event = |task, agent: &str, state: &str| team::Event {
            agent: agent.into(),
            task: Some(task),
            state: state.into(),
            detail: "Do not interpret this output as a model".into(),
        };
        let models = HashMap::from([("worker".into(), "gpt-6.2".into())]);
        let task = task(Status::Claimed);
        assert_eq!(
            running_model(&task, &models, &[event(8, "worker", "working")]),
            Some("gpt-6.2")
        );
        assert_eq!(
            running_model(&task, &models, &[event(9, "worker", "working")]),
            None
        );
        assert_eq!(
            running_model(&task, &models, &[event(8, "other", "working")]),
            None
        );
        assert_eq!(
            running_model(
                &task,
                &models,
                &[event(8, "worker", "working"), event(8, "worker", "error")]
            ),
            None
        );
    }
}
