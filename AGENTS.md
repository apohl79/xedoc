## Active reminders

<!--
  Phase-tagged checklist items. The model reads this at session start and
  re-checks it when reaching each tagged phase. Format:

    - [phase] description of the required action

  Supported phases: pre-edit, pre-commit, post-turn.
  Phases are intentionally sparse — only add a phase when a documented
  checklist item needs it. Overlapping phases
  (e.g. post-turn vs pre-commit) create noise without benefit.
-->

- [pre-commit] On `main`, bump `[workspace.package].version` in `xedoc-rs/Cargo.toml` (and `xedoc-rs/Cargo.lock`) in every commit or merge that changes code shipped in the binary, following Conventional Commits (`feat` → minor, `fix`/`perf`/`refactor` → patch, `!`/`BREAKING CHANGE` → major). Do not bump it for documentation, installer, test-only, or instruction-only changes.
- [pre-edit] Re-read the repository evidence gate in AGENTS.md before touching source files.

# Rust/xedoc-rs

In the xedoc-rs folder where the rust code lives:

- Crate names are prefixed with `xedoc-`. For example, the `core` folder's crate is named `xedoc-core`
- When using format! and you can inline variables into {}, always do that.
- Install any commands the repo relies on (for example `just`, `rg`, or `cargo-insta`) if they aren't already available before running instructions here.
- Never add or modify any code related to `CODEX_SANDBOX_NETWORK_DISABLED_ENV_VAR` or `CODEX_SANDBOX_ENV_VAR`.
  - You operate in a sandbox where `CODEX_SANDBOX_NETWORK_DISABLED=1` will be set whenever you use the `shell` tool. Any existing code that uses `CODEX_SANDBOX_NETWORK_DISABLED_ENV_VAR` was authored with this fact in mind. It is often used to early exit out of tests that the author knew you would not be able to run given your sandbox limitations.
  - Similarly, when you spawn a process using Seatbelt (`/usr/bin/sandbox-exec`), `CODEX_SANDBOX=seatbelt` will be set on the child process. Integration tests that want to run Seatbelt themselves cannot be run under Seatbelt, so checks for `CODEX_SANDBOX=seatbelt` are also often used to early exit out of tests, as appropriate.
- Always collapse if statements per https://rust-lang.github.io/rust-clippy/master/index.html#collapsible_if
- Always inline format! args when possible per https://rust-lang.github.io/rust-clippy/master/index.html#uninlined_format_args
- Use method references over closures when possible per https://rust-lang.github.io/rust-clippy/master/index.html#redundant_closure_for_method_calls
- Avoid bool or ambiguous `Option` parameters that force callers to write hard-to-read code such as `foo(false)` or `bar(None)`. Prefer enums, named methods, newtypes, or other idiomatic Rust API shapes when they keep the callsite self-documenting.
- When you cannot make that API change and still need a small positional-literal callsite in Rust, follow the `argument_comment_lint` convention:
  - Use an exact `/*param_name*/` comment before opaque literal arguments such as `None`, booleans, and numeric literals when passing them by position.
  - A method's sole non-self argument is exempt when the method and parameter names match, such as `.enabled(false)` for `fn enabled(&self, enabled: bool)`.
  - Do not add these comments for string or char literals unless the comment adds real clarity; those literals are intentionally exempt from the lint.
  - The parameter name in the comment must exactly match the callee signature.
  - You can run `just argument-comment-lint` to run the lint check locally. This is powered by Bazel, so running it the first time can be slow if Bazel is not warmed up, though incremental invocations should take <15s. Most of the time, it is best to update the PR and let CI take responsibility for checking this (or run it asynchronously in the background after submitting the PR). Note CI checks all three platforms, which the local run does not.
- When possible, make `match` statements exhaustive and avoid wildcard arms.
- Newly added traits should include doc comments that explain their role and how implementations are expected to use them.
- Discourage both `#[async_trait]` and `#[allow(async_fn_in_trait)]` in Rust traits.
  - Prefer native RPITIT trait methods with explicit `Send` bounds on the returned future, as in `3c7f013f9735` / `#16630`.
  - Preferred trait shape:
    `fn foo(&self, ...) -> impl std::future::Future<Output = T> + Send;`
  - Implementations may still use `async fn foo(&self, ...) -> T` when they satisfy that contract.
  - Do not use `#[allow(async_fn_in_trait)]` as a shortcut around spelling the future contract explicitly.
- When writing tests, prefer comparing the equality of entire objects over fields one by one.
- Do not add tests for values that are statically defined.
- Do not add negative tests for logic that was removed.
- Do not add general product or user-facing documentation to the `docs/` folder. The official Xedoc documentation lives elsewhere. The exception is app-server API documentation, which is covered by the app-server guidance below.
- Prefer private modules and explicitly exported public crate API.
- If you change `ConfigToml` or nested config types, run `just write-config-schema` to update `xedoc-rs/core/config.schema.json`.
- When working with MCP tool calls, prefer using `xedoc-rs/xedoc-mcp/src/mcp_connection_manager.rs` to handle mutation of tools and tool calls. Aim to minimize the footprint of changes and leverage existing abstractions rather than plumbing code through multiple levels of function calls.
- Do not call `reset_client_session` unnecessarily; let the incremental check logic decide whether to reuse the previous request.
- If you change Rust dependencies (`Cargo.toml` or `Cargo.lock`), run `just bazel-lock-update` from the
  repo root to refresh `MODULE.bazel.lock`, and include that lockfile update in the same change.
- Refresh `xedoc-rs/Cargo.lock` after dependency removals without upgrading unrelated packages
  (`cargo update --workspace`). Verify resolution with
  `cargo metadata --locked --format-version 1 --manifest-path xedoc-rs/Cargo.toml`;
  `--no-deps` does not validate dependency lockfile freshness.
- After dependency changes, run `just bazel-lock-check` from the repo root so lockfile drift is caught
  locally before CI.
- Xedoc uses its own semantic version, independent of the upstream Codex version. Every `main`
  commit or merge that changes code shipped in the binary must bump `[workspace.package].version` in
  `xedoc-rs/Cargo.toml` (and the matching `xedoc-rs/Cargo.lock` entries) per Conventional Commits:
  `feat` → minor, `fix`/`perf`/`refactor` → patch, `!`/`BREAKING CHANGE` → major. Release tags are
  `v[version]`.
- Bazel does not automatically make source-tree files available to compile-time Rust file access. If
  you add `include_str!`, `include_bytes!`, `sqlx::migrate!`, or similar build-time file or
  directory reads, update the crate's `BUILD.bazel` (`compile_data`, `build_script_data`, or test
  data) or Bazel may fail even when Cargo passes.
- Do not create small helper methods that are referenced only once.
- For tracing async work, instrument the function or method definition with
  `#[tracing::instrument(...)]` instead of attaching spans to futures with
  `.instrument(...)` at call sites. Before adding instrumentation, check whether the callee—or
  the implementation method it immediately delegates to—is already instrumented.
- Avoid large modules:
  - Prefer adding new modules instead of growing existing ones.
  - Target Rust modules under 500 LoC, excluding tests.
  - If a file exceeds roughly 800 LoC, add new functionality in a new module instead of extending
    the existing file unless there is a strong documented reason not to.
  - This rule applies especially to high-touch files that already attract unrelated changes, such
    as `xedoc-rs/tui/src/app.rs`, `xedoc-rs/tui/src/bottom_pane/chat_composer.rs`,
    `xedoc-rs/tui/src/bottom_pane/footer.rs`, `xedoc-rs/tui/src/chatwidget.rs`,
    `xedoc-rs/tui/src/bottom_pane/mod.rs`, and similarly central orchestration modules.
  - When extracting code from a large module, move the related tests and module/type docs toward
    the new implementation so the invariants stay close to the code that owns them.
  - Avoid adding new standalone methods to `xedoc-rs/tui/src/chatwidget.rs` unless the change is
    trivial; prefer new modules/files and keep `chatwidget.rs` focused on orchestration.
- When running Rust commands (e.g. `just fix` or `bazel test`) be patient with the command and never try to kill them using the PID. Rust lock can make the execution slow, this is expected.
- Use scoped Bazel targets for Rust build, check, test, and lint validation instead of `cargo check`, `cargo build`, or `cargo test`. This reuses remote execution and cache for faster release builds while avoiding local `xedoc-rs/target` artifacts.

Run `just fmt` (in the `xedoc-rs` directory) automatically after you have finished making code changes anywhere in this repository; do not ask for approval to run it.

### Experimental-harness test policy

Xedoc is a personal experimental harness, not a supported product for other users. Fast local
development cycles take priority. Unit tests are retired: do not add, run, repair, or restore
them unless the user explicitly changes that policy. Do not replace them one for one with a
large E2E suite or run full suites/platform matrices by default.

Proactively verify every testable code or configuration change through narrowly scoped
functional/user acceptance scenarios using the current artifact and configuration. Define the
observable outcome before editing; execute only scenarios affected by the change and report
expected versus observed results with evidence. Compilation, linting, parsing, source
inspection, and reviewer approval are supporting checks, not acceptance verification.

Use `just test <bazel-target> [test-options...]` for an explicitly selected acceptance target.
External integration tests remain under each crate's `tests/` directory. The small retained
source-local socket/process/TUI scenarios use manual `*-functional-tests` targets; select the
relevant target and scenario explicitly. Lint production targets without compiling test harnesses.

For TUI changes, exercise changed interactions in a real tmux session using a binary built from
the current changes. Send the changed key bindings and verify the resulting UI/state, including
reverse transitions when relevant. For browser changes, exercise the browser flow and inspect
the outcome; an HTTP-only check does not prove it. Verify configuration through its consumer.

Use isolated environments where possible. Testing does not authorize destructive actions,
production changes, restarts, or new integrations. If execution remains blocked after safe
available routes, report **implemented but acceptance-unverified**, the concrete blocker, and
the remaining scenario. A test that fails before execution is not acceptance evidence.
Only the user can waive required acceptance verification.

Use scoped production Bazel targets for lint/build validation. Run acceptance on the final
artifact; after a relevant fix, formatting change, or review edit, rebuild as needed and rerun
only affected scenarios. Retain unrelated valid evidence instead of rerunning everything.

## The `xedoc-core` crate

Over time, the `xedoc-core` crate (defined in `xedoc-rs/core/`) has become bloated because it is the largest crate, so it is often easier to add something new to `xedoc-core` rather than refactor out the library code you need so your new code neither takes a dependency on, nor contributes to the size of, `xedoc-core`.

To that end: **resist adding code to xedoc-core**!

Particularly when introducing a new concept/feature/API, before adding to `xedoc-core`, consider whether:

- There is an existing crate other than `xedoc-core` that is an appropriate place for your new code to live.
- It is time to introduce a new crate to the Cargo workspace for your new functionality. Refactor existing code as necessary to make this happen.

Likewise, when reviewing code, do not hesitate to push back on PRs that would unnecessarily add code to `xedoc-core`.

## Code Review Rules

### Crate API surface

Keep crate API surfaces as small as possible. Avoid proliferating test-only helpers.

### Model visible context

Xedoc maintains a context (history of messages) that is sent to the model in inference requests.

1. No history rewrite - the context must be built up incrementally.
2. Avoid frequent changes to context that cause cache misses.
3. No unbounded items - everything injected in the model context must have a bounded size and a hard cap.
4. No items larger than 10K tokens.
5. Highlight new individual items that can cross >1k tokens as P0. These need an additional manual review.
6. All injected fragments must be defined as structs in `core/context` and implement ContextualUserFragment trait

### Breaking changes

Search for breaking changes in external integration surfaces:

- app-server APIs
- raw response item events (`rawResponseItem/*`), even while experimental
- CLI parameters
- configuration loading
- resuming sessions from existing rollouts

### Test authoring guidance

Prefer existing acceptance tools and small behavioral scenarios over new infrastructure.
Core integration tests are under `core/tests/suite` and use `test_xedoc` to set up a test
instance. Preserve shared support needed by these scenarios; avoid new test-only production APIs.

Check whether there are existing helpers to make tests more streamlined and readable.

### Change size guidance (800 lines)

Unless the change is mechanical the total number of changed lines should not exceed 800 lines.
For complex logic changes the size should be under 500 lines.

If the change is larger, explore whether it can be split into reviewable stages and identify the smallest coherent stage to land first.
Base the staging suggestion on the actual diff, dependencies, and affected call sites.

## TUI style conventions

See `xedoc-rs/tui/styles.md`.

## TUI code conventions

- Use concise styling helpers from ratatui’s Stylize trait.
  - Basic spans: use "text".into()
  - Styled spans: use "text".red(), "text".green(), "text".magenta(), "text".dim(), etc.
  - Prefer these over constructing styles with `Span::styled` and `Style` directly.
  - Example: patch summary file lines
    - Desired: vec!["  └ ".into(), "M".red(), " ".dim(), "tui/src/app.rs".dim()]

### TUI Styling (ratatui)

- Prefer Stylize helpers: use "text".dim(), .bold(), .cyan(), .italic(), .underlined() instead of manual Style where possible.
- Prefer simple conversions: use "text".into() for spans and vec![…].into() for lines; when inference is ambiguous (e.g., Paragraph::new/Cell::from), use Line::from(spans) or Span::from(text).
- Computed styles: if the Style is computed at runtime, using `Span::styled` is OK (`Span::from(text).set_style(style)` is also acceptable).
- Avoid hardcoded white: do not use `.white()`; prefer the default foreground (no color).
- Chaining: combine helpers by chaining for readability (e.g., url.cyan().underlined()).
- Single items: prefer "text".into(); use Line::from(text) or Span::from(text) only when the target type isn’t obvious from context, or when using .into() would require extra type annotations.
- Building lines: use vec![…].into() to construct a Line when the target type is obvious and no extra type annotations are needed; otherwise use Line::from(vec![…]).
- Avoid churn: don’t refactor between equivalent forms (Span::styled ↔ set_style, Line::from ↔ .into()) without a clear readability or functional gain; follow file‑local conventions and do not introduce type annotations solely to satisfy .into().
- Compactness: prefer the form that stays on one line after rustfmt; if only one of Line::from(vec![…]) or vec![…].into() avoids wrapping, choose that. If both wrap, pick the one with fewer wrapped lines.

### Text wrapping

- Always use textwrap::wrap to wrap plain strings.
- If you have a ratatui Line and you want to wrap it, use the helpers in tui/src/wrapping.rs, e.g. word_wrap_lines / word_wrap_line.
- If you need to indent wrapped lines, use the initial_indent / subsequent_indent options from RtOptions if you can, rather than writing custom logic.
- If you have a list of lines and you need to prefix them all with some prefix (optionally different on the first vs subsequent lines), use the `prefix_lines` helper from line_utils.

## Tests

### Snapshot tests

Keep snapshots only when a retained functional/integration scenario asserts them. Run that
specific scenario and inspect any changed snapshot before accepting it. A rendering snapshot
alone does not replace exercising the changed interaction through the real UI.

### Benchmarks

cargo benchmarks can be run with `just bench`, use the divan crate to write new ones.

Use `just bench-smoke` to dry-run the benchmark for a single iteration to ensure it works.

### Test assertions

- Tests should use pretty_assertions::assert_eq for clearer diffs. Import this at the top of the test module if it isn't already.
- Prefer deep equals comparisons whenever possible. Perform `assert_eq!()` on entire objects, rather than individual fields.
- Avoid mutating process environment in tests; prefer passing environment-derived flags or dependencies from above.

### Spawning workspace binaries in tests (Cargo vs Bazel)

- Prefer `xedoc_utils_cargo_bin::cargo_bin("...")` over `assert_cmd::Command::cargo_bin(...)` or `escargot` when tests need to spawn first-party binaries.
  - Under Bazel, binaries and resources may live under runfiles; use `xedoc_utils_cargo_bin::cargo_bin` to resolve absolute paths that remain stable after `chdir`.
- When locating fixture files or test resources under Bazel, avoid `env!("CARGO_MANIFEST_DIR")`. Prefer `xedoc_utils_cargo_bin::find_resource!` so paths resolve correctly under both Cargo and Bazel runfiles.

### Integration tests

#### xedoc_core integration testing

- Prefer the utilities in `core_test_support::responses` when writing end-to-end Xedoc tests.
- Use `TestXedocBuilder::build_with_auto_env()` by default to ensure that new tests work with
  foreign app/exec OSes.
- All `mount_sse*` helpers return a `ResponseMock`; hold onto it so you can assert against outbound `/responses` POST bodies.
- Use `ResponseMock::single_request()` when a test should only issue one POST, or `ResponseMock::requests()` to inspect every captured `ResponsesRequest`.
- `ResponsesRequest` exposes helpers (`body_json`, `input`, `function_call_output`, `custom_tool_call_output`, `call_output`, `header`, `path`, `query_param`) so assertions can target structured payloads instead of manual JSON digging.
- Build SSE payloads with the provided `ev_*` constructors and the `sse(...)`.
- Prefer `wait_for_event` over `wait_for_event_with_timeout`.
- Prefer `mount_sse_once` over `mount_sse_once_match` or `mount_sse_sequence`

- Typical pattern:

  ```rust
  let mock = responses::mount_sse_once(&server, responses::sse(vec![
      responses::ev_response_created("resp-1"),
      responses::ev_function_call(call_id, "shell", &serde_json::to_string(&args)?),
      responses::ev_completed("resp-1"),
  ])).await;

  xedoc.submit(Op::UserTurn { ... }).await?;

  // Assert request body if needed.
  let request = mock.single_request();
  // assert using request.function_call_output(call_id) or request.json_body() or other helpers.
  ```

#### app-server integration testing

- Tests should exercise app-server's public JSON-RPC API.
- Use similar server mocking as for core integration tests.
- Use `TestAppServer::builder().build()` and `TestAppServer::send_thread_start_request_with_auto_env()`
  by default to ensure that new tests work with foreign app/exec OSes.

## App-server API Development Best Practices

These guidelines apply to app-server protocol work in `xedoc-rs`, especially:

- `app-server-protocol/src/protocol/common.rs`
- `app-server-protocol/src/protocol/v2.rs`
- `app-server/README.md`

### Core Rules

- All active API development should happen in app-server v2. Do not add new API surface area to v1.
- Follow payload naming consistently:
  `*Params` for request payloads, `*Response` for responses, and `*Notification` for notifications.
- Expose RPC methods as `<resource>/<method>` and keep `<resource>` singular (for example, `thread/read`, `app/list`).
- Always expose fields as camelCase on the wire with `#[serde(rename_all = "camelCase")]` unless a tagged union or explicit compatibility requirement needs a targeted rename.
- Always expose string enum values as camelCase on the wire with matching serde and TS `rename_all = "camelCase"` annotations unless an explicit compatibility requirement needs targeted renames.
- Exception: config RPC payloads are expected to use snake_case to mirror config.toml keys (see the config read/write/list APIs in `app-server-protocol/src/protocol/v2.rs`).
- Always set `#[ts(export_to = "v2/")]` on v2 request/response/notification types so generated TypeScript lands in the correct namespace.
- Never use `#[serde(skip_serializing_if = "Option::is_none")]` for v2 API payload fields.
  Exception: client->server requests that intentionally have no params may use:
  `params: #[ts(type = "undefined")] #[serde(skip_serializing_if = "Option::is_none")] Option<()>`.
- Keep Rust and TS wire renames aligned. If a field or variant uses `#[serde(rename = "...")]`, add matching `#[ts(rename = "...")]`.
- For discriminated unions, use explicit tagging in both serializers:
  `#[serde(tag = "type", ...)]` and `#[ts(tag = "type", ...)]`.
- Prefer plain `String` IDs at the API boundary (do UUID parsing/conversion internally if needed).
- Timestamps should be integer Unix seconds (`i64`) and named `*_at` (for example, `created_at`, `updated_at`, `resets_at`).
- For experimental API surface area:
  use `#[experimental("method/or/field")]`, derive `ExperimentalApi` when field-level gating is needed, and use `inspect_params: true` in `common.rs` when only some fields of a method are experimental.

### Client->server request payloads (`*Params`)

- Every optional field must be annotated with `#[ts(optional = nullable)]`. Do not use `#[ts(optional = nullable)]` outside client->server request payloads (`*Params`).
- Optional collection fields (for example `Vec`, `HashMap`) must use `Option<...>` + `#[ts(optional = nullable)]`. Do not use `#[serde(default)]` to model optional collections, and do not use `skip_serializing_if` on v2 payload fields.
- When you want omission to mean `false` for boolean fields, use `#[serde(default, skip_serializing_if = "std::ops::Not::not")] pub field: bool` over `Option<bool>`.
- For new list methods, implement cursor pagination by default:
  request fields `pub cursor: Option<String>` and `pub limit: Option<u32>`,
  response fields `pub data: Vec<...>` and `pub next_cursor: Option<String>`.

### Development Workflow

- Update app-server docs/examples when API behavior changes (at minimum `app-server/README.md`).
- Regenerate schema fixtures when API shapes change:
  `just write-app-server-schema`
  (and `just write-app-server-schema --experimental` when experimental API fixtures are affected).
- Validate with `bazel test //xedoc-rs/app-server-protocol/...`.
- Avoid boilerplate tests that only assert experimental field markers for individual
  request fields in `common.rs`; rely on schema generation/tests and behavioral coverage instead.

## Python Development Best Practices

### Ignore Python 2 compatibility

This project uses Python 3+. You should not use the `__future__` module.

If you need to worry about feature compatibility between different 3.xx point releases, check the
closest `pyproject.toml`'s `requires-python` field to see what minimum runtime version is supported.

## Platform Support

Tests and features must support Linux, macOS and Windows unless feature is explicitly OS-specific.

Xedoc supports running connected app-server and exec-server on different operating systems.

## Release build hosts

- Apple silicon Macs use the normal release workflow; no Intel-specific Xcode setup is needed.
- On the Intel Mac mini 2018 release host running macOS Sequoia 15.7.4 (validated
  2026-12-03), use Xcode 26.3 for iOS 26 builds. Verify the active toolchain with
  `xcodebuild -version` and `xcrun --sdk iphoneos --show-sdk-version` before releasing;
  this setup reports Xcode 26.3 and iOS SDK 26.2. “Universal” describes CPU
  architectures, not the minimum macOS version: Xcode 26.6 requires macOS Tahoe
  26.2, which does not support this Mac mini.
- When changing Xcode versions, do not assume `--resume` validates the SDK in cached
  iOS outputs. It can reuse a version-matching
  `dist/xedoc/<version>/xedoc-ios-<version>.zip` and TestFlight archive at
  `dist/xedoc/.ios-archive/Xedoc.xcarchive` even if they were built with an older
  SDK. Check `DTSDKName` in `Products/Applications/Xedoc.app/Info.plist` inside the
  archive. If stale, move the archive aside rather than deleting it, then rebuild
  iOS without publishing before resuming the full release:

  ```sh
  python3 scripts/build_xedoc_release.py --ios-only --force --skip-github-release --skip-testflight
  scripts/build_xedoc_release.sh --resume \
    --target macos-arm64 \
    --target macos-x86_64 \
    --target linux-arm64 \
    --target linux-x86_64 \
    --target windows-x86_64
  ```
