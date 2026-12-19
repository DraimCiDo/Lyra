# Local task workflows

Base: draft PR #7, `c7eb1f4`. Scope: one optional Lyra-authored preset per
local v2 CLI task. Reuse the declarative skill schema; add no imports,
saved fields, network calls, dependencies or tools. Re-select explicitly on
resume. HTTP tasks, Desktop and the managed team are unchanged.

- [x] Audit the existing local skill loader and v2 task entry points.
- [x] Implement the fixed catalog and explicit selection.
- [x] Verify on the pinned Linux toolchain.

Accept only catalog IDs. Preserve task text and the checker/Apply boundary,
including after a model emits an unsupported action. Use fake model and
checker responses for scope tests; no GGUF download or provider access.

Linux / Rust 1.99.1: five focused workflow tests and the v2 runtime suite
passed. Full native core: 139 passed; one opt-in Docker test was not run.
The built CLI lists both options in the `task` and `resume` help. Native Windows,
real GGUF responses and feature-enabled HTTP acceptance were not run here.
