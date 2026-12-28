# Polaris TS / Rust reproducible benchmark (test-only)

Compare the **retrieval engine**, not different repository contents:

| Role | Commit | Tree |
| --- | --- | --- |
| Baseline engine, before #123 | `a941f8080223ef4aa1e86d56d9e79d3c60a71d97` | `b4e7f8f3c1c275989e1ea21c062e15f0146987ef` |
| Current engine, #142 actual merge | `bfa50fb62b370992abdce4b9c2c792b0962dcaa1` | `407a6a7ed29d3e661a16c8fabcf21448bf0809de` |
| Real Nova Rust target, #141 | `ef08c299f66acc961a2cadba69b499aa2e513477` | `6ccb3a40e5412119a15a8686d8e65d4da9aa658e` |
| Real Vega TypeScript target, #259 | `561fa6fd72ab8571d8ccaa17952ee46d8bd1e357` | `69fd67365ae9fdde41126c8ab85a5a77a84fc867` |

Use exact, separate, fresh Git worktrees for the two target repositories.
Apply the same test-only commit to both engine revisions. No dependency install
or model key in the target checkouts; use the existing native build/test
environment of Nova. The diagnostic may legitimately exit nonzero when a
first-packet gap or wrong binding is observed; preserve all JSON results and
do not weaken the oracle to pass a candidate. This is not a release gate yet.

Example from each engine checkout, with native Rust and the application's
existing build dependencies present (Bash):
```sh
export NOVA_POLARIS_REAL_NOVA_ROOT=/absolute/path/to/clean/nova-at-ef08c299
export NOVA_POLARIS_REAL_VEGA_ROOT=/absolute/path/to/clean/vega-at-561fa6fd
cd src-tauri
cargo test --lib ts_rust_matrix -- --nocapture --test-threads=1
cargo test --lib ts_rust_matrix -- --ignored --nocapture --test-threads=1
```
Run and save each command's exit status and full stdout/stderr for both engines
even if the first command fails. First-packet diagnostic cases (including the real repositories) are explicitly
ignored in ordinary native tests until the measurements establish a justified
release contract; **they only count when the second command is run with both
actual pinned complete targets**. They assert exact commit/tree, clean checkout,
exact Git blob and each exact source line's SHA-256, then run real native
Workspace indexing/assembly on the complete repository, not a copied source
snippet. The six questions and gold ranges are fixed before comparing engines.
Two JSON fixtures contain the exact gold and explicit adversarial source lines.

The dedicated workflow `Polaris TS-Rust diagnostic` executes both engines on
Linux independently, once each, with exact target checkouts and identical fixture
SHA-256s. It compiles one native libtest executable per engine, runs controls
and comparison even when controls fail, and uploads exit statuses, source
validation, build logs and all 64 measurement records. Actual diagnostic
failures are deliberately visible. The pre-existing product CI stays intact.

### Matrix and metrics
- 20 synthetic multi-file TS, TSX and Rust cases: unique named overflow,
  import/export/module alias and re-export, precise overlapping prefix/middle/
  suffix, local/parameter shadowing, ambiguous binding. 178 gold source rows;
  30 specifically forbidden wrong-source rows.
- Six real tasks: Nova account parsing/config/catalog and Polaris path handling;
  Vega user settings/usage/provider/browser scope. 392 exact required source rows.
- Both focused and compact forms. Unit diagnostic compact budget 9 KiB; full
  `run_with_delivery` packet including stats must fit 10 KiB. Roots, small byte
  budget, unknown name cap, and broad same-file cap controls checked separately.
- Offered named cases use only exact candidates returned by the actual engine
  (not gold-injected selections). Fixed dependency cases give both revisions
  the same explicit selector response; thus isolate dependency resolution and
  assembly. This is a controlled selector, not an evaluation of the quality
  of a commercial model's decisions.
- Each JSON `POLARIS_MATRIX` record counts exact line-number AND path AND complete
  original line content in real first packets, wrong binding lines, duplicate
  tracked rows, packet bytes, source rows and output file count. Headers,
  mention of symbol names, and snippets from other files cannot satisfy gold.
- Oracle-directed missing ranges use actual production Workspace batch/read and
  count requested slices, real read headers, and exact recovered rows. These
  are host supplemental reads, not main-model requests. A real model may make
  different decisions/round-trips. Partial/clipped receipts do not get credit.
- Six synthetic and six real controlled loopback runs use the actual
  `run_with_delivery` pipeline and record actual request count. The fixture sends
  exactly one local HTTP response; no commercial model, key, budget or
  external network request. The host follow-up count is measured separately.
- Timings are actual in-process wall-clock millisecond measurements; cold vs
  warm and full model latency are not inferred. Full-repository index timing
  is measured separately from briefing/assembly and supplemental receipt time.
  Full selector run measures end-to-end controlled local delivery and labels
  its internal phase counters as zero (not independently measured).
- No paid-model latency, real-provider speed, physical-device performance,
  or model-level supplemental turn savings are claimed from this diagnostic.

The implementation adds only fixtures and a cfg(test) module; no production
retrieval, API, permissions, or release workflow change. Use diagnostic results
to prioritize a separate narrow generic fix only if it actually proves a gap
or irrelevant-source regression. Preserve the negative controls.
