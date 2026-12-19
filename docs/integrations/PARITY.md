# ECC + OmniRoute parity tracker

Source projects: [ECC](https://github.com/affaan-m/ECC) (also [Everything Claude Code](https://github.com/affaan-m/everything-claude-code)) and [OmniRoute](https://github.com/cheaper-inference/OmniRoute).
See [integration plan](../plans/0010-unified-ecc-omniroute.md).

**Status semantics:** planned = not implemented; implemented = code exists but not
necessarily validated; verified = tests + Windows acceptance recorded; unsupported
= consciously excluded with rationale. Do not infer status from upstream claims.
Core upstream audit is pinned to ECC b38be6a7f6350964d59328b52f0624e1d1d552d1
and OmniRoute 139070680f77728e2309eb4df18463282a1c990a (both MIT).
The complete feature inventory/SBOM in P00 remains pending; see
[stage 1](../plans/0012-ecc-omniroute-stage-1.md).

| Source | Feature family | Lyra destination | Status | Acceptance |
| --- | --- | --- | --- | --- |
| ECC | Sequential researcher/coder/reviewer roles and proposal/apply | src/agent.rs | implemented before integration | Existing agent tests; not worktree orchestration |
| Lyra | GitHub connector (issues, PR, files, comment, publish PR) | src/github.rs | implemented | Loopback stub tests; live GitHub not exercised |
| ECC | Worktrees, checkpoints and extended orchestration | src/v2/hub/ | implemented (preview) | Shared hub plus managed CLI/local workers, explicit team limits/consent, owner-approved local task breakdown and checkpoint retry; managed-team checks in progress, real multi-provider sessions not exercised; plans 0021/0022 |
| ECC | Explicit role contracts, scoped tools, structured recovery feedback | src/agent_runtime.rs / src/agent.rs | verified in stage 1 | Recovery/read_only/native fixture tests; plan 0012 |
| ECC | JSON packs, bounded SKILL.md/catalog import, explicit multiple selection | src/skills.rs / src/desktop/skills.rs / src/agent_runtime.rs | verified in stage 2a (CPU) | Catalog/CLI/migration tests + native Windows; plan 0015; full YAML, versioning and resources pending |
| ECC | Original, explicitly selected local v2 task workflow guides | src/v2/workflow.rs / src/v2/cli.rs | implemented (preview) | Focused CLI and checker-boundary regressions; no upstream skill assets, HTTP, Desktop or managed-team integration |
| ECC | Selective install of complete upstream packs | Skills Registry | planned | P06 |
| ECC | Local selective declarative snapshots, provenance hash, one-version rollback | src/skill_package.rs / Desktop | verified in stage 2b (CPU) | Windows/Linux tests + native CLI/Desktop; plan 0016; no resources or upstream updater |
| ECC | Rules, commands, language packs | Rules/Commands | planned | P06/P12 |
| ECC | Hooks | Event Bus | planned | P08 |
| ECC | MCP | src/v2/hub/mcp.rs | server implemented (hub tools); client planned | JSON-RPC stdio tests; real Claude Code client connected (`claude mcp list`); Codex client not exercised; Lyra cannot yet call external MCP servers |
| ECC | Session memory and checkpoints | Memory | planned | P09 |
| ECC | Instincts/continuous learning | Learning | planned | P09 |
| ECC | Token optimization | Context Optimizer | planned | P04/P05 |
| OmniRoute | Request-local lossless pooling of repeated tool results | src/context_optimizer.rs | verified in stage 1 | Exact round-trip / actual HTTP body comparison; plan 0012 |
| ECC | Security/verification/evals | Security/Verification | planned | P10 |
| OmniRoute | Provider-neutral DTOs, output budget/capability validation, allowlist | src/model_gateway.rs | implemented | Contract unit tests; complete P01 not claimed |
| OmniRoute | OpenAI-compatible text HTTP and local GGUF adapters | src/provider_http.rs / src/agent_runtime.rs | implemented | Loopback HTTP tests / CPU GGUF smoke; paid APIs unverified |
| OmniRoute | Registry, ordered CLI chat fallback, transient error filtering | src/routing.rs / src/lib.rs | implemented | Stub/HTTP fallback tests; task uses one selected backend |
| OmniRoute | Weighted/cost/quota routing, health tracking, provider catalog | Router / Gateway Policy | planned | P03/P12 |
| OmniRoute | Shared cloud-task timeout | src/agent.rs / src/provider_http.rs | implemented | Expired-deadline and multi-call/body-read regression tests |
| OmniRoute | 12 compression engine categories | Context Optimizer | planned | P04/P05/P12 |
| OmniRoute | Cache, memory, cost telemetry | Cache/Usage | planned | P05/P09 |
| OmniRoute | MCP/A2A/ACP, API endpoints | Protocols | planned | P08/P12 |
| OmniRoute | Security, PII, plugins | Policy/Plugins | planned | P10/P12 |
| OmniRoute | Multimodal and remote operation | Gateway Extensions | planned | P12 |
| OmniRoute | Transparent MITM / TLS impersonation | None | unsupported | Requires separate review |
| Lyra | Basic Desktop history window, shared across chat/task/project | src/desktop/chat.rs | integrated from PR #2 into PR #3 | Exact 12/6 boundaries and unchanged latest request tests |
| Lyra | Opt-in Desktop HTTP chat/task and skill selection | src/desktop.rs | implemented | Native smoke + unit tests; full interactive acceptance pending |
| Lyra | CUDA Auto/Balanced resource estimates | src/resources.rs / src/inference.rs | implemented | Metadata/budget tests; GPU runtime unverified |

P00 must replace these families with a granular feature inventory pinned to
exact upstream SHA and link each to a test. A broad family row is not proof of
feature parity.

## Verification evidence

On pre-fix head `caeed74`, [Windows CI](https://github.com/DraimCiDo/Lyra/actions/runs/41310505003)
passed Desktop and HTTP Clippy/tests, CPU GGUF smoke, release build and Desktop
launch smoke. The Linux job exhausted disk while restoring a whole-target cache;
the integration fix starts a smaller v2 cache and disables CI debug/incremental data.
[CUDA CI](https://github.com/DraimCiDo/Lyra/actions/runs/41310505143) failed to find
the Visual Studio CUDA toolset; the fix includes its installation and a preflight.
These historical results do not verify the modified head. See
[integration fixes](../plans/0011-pr-integration-fixes.md) for current checks.
The final-code [CUDA build](https://github.com/DraimCiDo/Lyra/actions/runs/41316498644)
passed on b1c9a98, whose source is identical to cd96b7d (only Markdown changed).
Its portable package also passed a native Windows partial-offload GGUF chat smoke
on a real NVIDIA device. This verifies that specific runtime path, not all GPUs,
OOM safety across configurations or coding quality. No paid provider was called.

After stage-1 recovery fixes, the small CRLF Python fixture completed with both
7B and 9B, followed by separate apply and unittest exit 0. See
[stage 1](../plans/0012-ecc-omniroute-stage-1.md) for scope and native evidence.
This narrow fixture does not establish general coding quality or complete P07/P10.

PR #3 was merged on 2026-11-01. Its final code head 688f3aa passed
[Windows/Linux checks](https://github.com/DraimCiDo/Lyra/actions/runs/41347699325)
and [CUDA compilation](https://github.com/DraimCiDo/Lyra/actions/runs/41347699259).
The subsequent catalog increment is tracked separately in
[stage 2a](../plans/0015-ecc-skill-catalog.md); these earlier checks do not verify it.
