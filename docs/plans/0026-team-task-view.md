# Desktop team task view

Base: draft PR #7, `cf04dc6`. Make the existing local Agents screen task-first:
give each card its state, unresolved dependencies, known worker and model
metadata, the last check's exact commit, and an inline route to review.
A missing or mismatched check must not look like a check on the viewed diff.

- [x] Reuse the local hub, managed supervision, and reviewed-commit flow.
- [x] Keep roster metadata local; do not infer a model from event text or a new roster.
- [x] Verify ordered task states, evidence labeling and headless rendering on Linux.

No new persistence, credentials, approvals, sync, external plugins, or server.
[Dynacho's rooms UI](https://github.com/resident-labs/dynacho#plugins) inspired
the presentation only; no source or runtime is imported.

Linux / Rust 1.99.1: Desktop library passed (215 passed, 5 opt-in ignored).
The egui fixture rendered the cards and clicked Review diff using a real
local Git worktree. It verified the displayed commit, patch and unchanged
Review state. Formatting passed. No native Windows or windowed smoke run.
