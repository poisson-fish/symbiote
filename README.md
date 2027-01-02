![Symbiote remote agent](img/symbiote-banner.png)

# Symbiote

Run a unified Symbiote agent on your own machines. Every agent can host chats, share project workspaces, and publish local or API model providers across your entire Nexus fleet.

**Upgrade all machines together.** Stop running agents and back up private state before upgrading. Run `./symbioted up` (or `.\symbioted.exe up` on Windows) to start the unified agent and manage everything through [Symbiote Nexus](https://symbiote.nexus/).

## Download

[Private alpha 0.1.0-alpha.26](https://github.com/poisson-fish/symbiote/releases/tag/v0.1.0-alpha.26) · [SHA256SUMS](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/SHA256SUMS) · [Signature](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/SHA256SUMS.minisig) · [Public key](https://symbiote.nexus/.well-known/symbiote.pub) · [All releases](https://github.com/poisson-fish/symbiote/releases)

Sign in to GitHub with repository access. Choose the machine that will run the software. On Unix, `uname -m` prints the CPU. Skip the “Source code” downloads unless you plan to build from source.

**Verified download from a trusted checkout** · With Python 3.10+, [Minisign](https://jedisct1.github.io/minisign/) and GitHub CLI signed in, run the following from the repository root. It downloads the native full package and checks the release signature, version, platform and SHA-256 before saving it. For static workers or another machine, add `--target` with a target such as `aarch64-unknown-linux-musl`.

```sh
python3 scripts/download-release.py v0.1.0-alpha.26
```

**Browser download** · Pick one archive and [verify it](#verify-a-browser-download) before extraction.

| Machine | Download | Includes |
| --- | --- | --- |
| macOS | [Apple silicon](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/symbiote-0.1.0-alpha.26-aarch64-apple-darwin.tar.gz) · [Intel](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/symbiote-0.1.0-alpha.26-x86_64-apple-darwin.tar.gz) | Unified agent and terminal |
| Linux with glibc or WSL 2 | [x86-64](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/symbiote-0.1.0-alpha.26-x86_64-unknown-linux-gnu.tar.gz) · [ARM64](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/symbiote-0.1.0-alpha.26-aarch64-unknown-linux-gnu.tar.gz) | Unified agent and terminal |
| Windows x64 | [Windows ZIP](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/symbiote-0.1.0-alpha.26-x86_64-pc-windows-msvc.zip) · [MinGW alternative](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/symbiote-0.1.0-alpha.26-x86_64-pc-windows-gnu.zip) | Native unified agent and terminal |
| Linux static | [x86-64](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/worker-0.1.0-alpha.26-x86_64-unknown-linux-musl.tar.gz) · [ARM64](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/worker-0.1.0-alpha.26-aarch64-unknown-linux-musl.tar.gz) · [ARMv7 hard float](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/worker-0.1.0-alpha.26-armv7-unknown-linux-musleabihf.tar.gz) · [RISC-V 64](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/worker-0.1.0-alpha.26-riscv64gc-unknown-linux-musl.tar.gz) | Static worker only |

Both Windows ZIPs include the [native agent](docs/windows-and-wsl.md#host-a-native-gateway). Use the MSVC build by default. Host PowerShell works without WSL. The optional disposable sandbox requires Docker with Linux containers.

### Verify a browser download

1. Save [SHA256SUMS](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/SHA256SUMS) and [SHA256SUMS.minisig](https://github.com/poisson-fish/symbiote/releases/download/v0.1.0-alpha.26/SHA256SUMS.minisig) next to your archive. Save the [independently hosted public key](https://symbiote.nexus/.well-known/symbiote.pub) as `symbiote.pub`. Keep this key for upgrades.
2. In that folder, run `minisign -V -p symbiote.pub -m SHA256SUMS`. Stop on any error.
3. Run `shasum -a 256 FILE` on macOS, `sha256sum FILE` on Linux or `Get-FileHash FILE -Algorithm SHA256` in PowerShell. Replace `FILE` with the archive name. Extract only when the digest matches the entry for the exact version and platform.

The release signature covers every archive through its checksum. The binaries lack Apple Developer ID, notarization and Windows Authenticode. See [platform limits](docs/operations.md#capability-matrix).

## Start an agent

From the extracted release directory, run **one command on each machine**:

| Platform | Command |
| --- | --- |
| macOS or Linux | `./symbioted up` |
| Windows x64 | `.\symbioted.exe up` |

Optionally pass a custom state directory or folder-browsing root (`./symbioted up ~/.symbiote --root ~/projects`).

On first launch, `symbioted up` initializes private state in `~/.symbiote`, starts the headless agent, and prints a one-use registration link (`https://symbiote.nexus/#connect=...`). Click that link in your browser to link the machine to your [Nexus account](https://symbiote.nexus/).

Once linked, open the machine’s settings in Nexus. Update Nexus and the agent together. Verify each machine settings change separately with a passkey or your current password. In chat, **Enable Turbo** authorizes automatic approvals for 15 minutes in that chat on this connection. Saving a default alone grants no access. Use **Lock Turbo** or reload to stop future automatic approvals. Other profiles keep manual review, with 15 minutes of one-click approvals after the first verified approval. Denying a request needs no verification. See [approval profiles](docs/chat.md#approval-profiles).

- In **Model providers**, add a local model server such as Ollama or LM Studio, or a hosted HTTPS API. As the owner, you can use each provider in every current and future workspace on this machine. Turn on **Share across fleet** to use it from your other machines over pinned mutual TLS. Credentials and local endpoints stay on the provider host.
- Choose **No workspace** in chat for a conversation without folder access or tools.
- In **Workspaces**, add a folder or select one to rename, pause, disconnect, or inspect it. Each folder has its own controls for reviewed edits, isolated tests, sandbox or host commands, and live diagnostics.
- In **Tools**, choose a workspace and select individual tools or turn off **Allow tools on this worker** for chat without tools or diagnostics. **Save permissions** applies the limits to every user and model on that workspace. [Web services](docs/operations.md#gateway-web-tools) includes search key management and public page retrieval.
- In **Access**, choose which folders, models and tools each teammate can use. For account protection, add a passkey, linked provider or authenticator app in **Settings → Account → Sign-in and security**. You can require verified sign-in or two-factor authentication.

For offline/self-hosted LAN or Tailscale setups without Nexus, `./symbioted shared setup-gateway ~/.symbiote-gateway` remains available.

## More ways to use Symbiote

Symbiote runs a standalone agent on Linux, macOS and the Windows x64 preview. Try the offline build-log demo, [connect a model](#connect-a-model), [review a change](#review-an-action) or [inspect the worker](#inspect-a-worker). The default scripted model needs no credentials. Standalone mode opens no network listener.

The [shared gateway](docs/gateway.md) adds passkey sign-in, paired terminals, scoped sessions and outbound workers. Start with the [isolated demo](docs/gateway.md#verify) or [set up a private network](docs/gateway.md#prepare-the-private-network).

| To do this | Read |
| --- | --- |
| Start a session, attach files or review a change in the browser | [Web chat](docs/chat.md) |
| Choose a worker, model provider or agent host | [Paired hosts and model preferences](docs/hosts.md) |
| Install a service, transfer files or restore a backup | [Deployment and recovery](docs/operations.md) |
| Host a Windows gateway or connect a Windows or WSL 2 worker | [Windows and WSL 2](docs/windows-and-wsl.md) |
| Pair a phone, manage prompt revisions or start a Linux shell | [Optional features](docs/optional-features.md) |
| Connect through an outbound-only private network | [Self-hosted relay](docs/relay.md) |

Service packages are experimental. Check the [platform matrix](docs/operations.md#capability-matrix) and test on your devices before relying on them.

## Try it

Install Rust 1.93 or newer and a C compiler for bundled SQLite. From the repository root, run

```sh
cargo run --locked -p symbiote -- local --workspace ./demo --provider mock
```

Type **Which test failed?** and press Enter. The mock follows the same script for any prompt. It searches [build.log](demo/build.log) for the first `FAILED`, requests the surrounding lines and streams the result. Line 7 identifies `cart::reject_negative_quantity`. The next line shows the assertion.

- **Tab** opens the [worker dashboard](#inspect-a-worker). Press it again to return to the chat.
- **Esc** cancels an active turn. **PgUp** and **PgDn** scroll the transcript.
- **Ctrl+Q** quits. Run the same command to restore the latest chat created for this workspace without invoking the provider. Quitting lets an accepted turn finish.
- Use `--new` to start another chat or `--session UUID` to reopen the one shown in the header. Only one local gateway can open a given session at a time.

### Where chats are saved

The TUI and child gateway exchange versioned JSON over an inherited Unix socket pair or anonymous Windows pipes. There is no listener or service to install. The gateway saves prompts, tool calls, excerpts, streamed text and usage in `$XDG_STATE_HOME/symbiote/sessions.sqlite3`, falling back to `~/.local/state/symbiote/sessions.sqlite3`. The Windows preview uses `%LOCALAPPDATA%\Symbiote\sessions.sqlite3`. Use `--state-dir PATH` for a different owner-only directory outside the workspace. History is plaintext. Keep secrets outside the workspace.

If a session is already open, return to that terminal or start another chat with `--new`. If a gateway stops mid-turn, reopening marks the unfinished run as interrupted. It does not resubmit the turn.

## Connect a model

The default `mock` stays offline. To use a streaming Chat Completions endpoint, create a private JSON file outside the workspace. Replace the example address and model ID with your server's values. Start with a text-only profile.

```json
{
  "chat": {
    "destination": "local",
    "endpoint": "http://127.0.0.1:8080/v1",
    "model": "qwen2.5-0.5b-instruct",
    "context_tokens": 4096,
    "features": ["usage"],
    "outbound": "prompt_only"
  },
  "dev": {
    "destination": "local",
    "endpoint": "http://127.0.0.1:8080/v1",
    "model": "your-tool-capable-model",
    "context_tokens": 8192,
    "features": ["read", "patch", "test", "usage"],
    "outbound": "workspace",
    "limits": {
      "seconds": 120
    }
  }
}
```

```sh
chmod 600 "$HOME/.config/symbiote/models.json"
cargo run --locked -p symbiote -- local --workspace ./demo \
  --profiles "$HOME/.config/symbiote/models.json" --provider chat
```

Use `--provider dev` only after reviewing the workspace and destination. The gateway accepts a base URL ending in `/v1` or a full URL ending in `/chat/completions` or `/messages` (native Anthropic). It disables proxies, redirects, HTTP retries and automatic fallback. The TUI shows the selected profile, model, origin and data policy. Changing the profile name, endpoint, model, trust anchor, data policy or feature list opens a separate history. Reopening a chat makes no model call.

| Destination | Required configuration |
| --- | --- |
| `local` | HTTP or HTTPS on a literal loopback IP. Use `127.0.0.1` or `[::1]`. |
| `hosted` | An explicit HTTPS endpoint. An optional absolute `ca_file` selects a private PEM trust anchor in place of public roots. |
| `tailnet` | Set `tailnet_ip` to the selected peer's IPv4 address in `100.64.0.0/10`. The gateway pins the endpoint hostname to this IP. Prefer HTTPS. Use HTTP only with a verified, encrypted route to that peer. The IP pin alone cannot verify the route or authenticate the server. |

For API key authentication add `"secret_file": "/absolute/path/to/key"` to the selected profile. The gateway reads a single raw key from that file. Native Messages uses the `x-api-key` header. Chat Completions uses bearer authentication. The profile, key and any CA file must be owner-only regular files outside the workspace, with one hard link. Never put a key in the URL, command line, chat or repository.

- `prompt_only` sends the system instructions, prompts and conversation context for this profile. Use an empty feature list for text-only servers. Add `usage` if the server supports `stream_options.include_usage`.
- `workspace` permits selected tools and their results to reach the model. Enable `read` for single-file reads, searches and directory listings. Add `grep` for recursive search. Enable `patch` for reviewed replacements, add `create` for new files, and use `test` for isolated Python tests or named worker test runners. Test output can include source text. [Worker details in the system prompt](#worker-details-in-the-system-prompt) require separate opt-in.
- The gateway accepts at most one structured tool call per response. Browser profiles and native Messages support progress text before a call. Add `replay` to workspace file profiles to opt into progress text with Chat Completions or [preserve tool context across paired calls](docs/gateway.md#send-a-png-and-reuse-context). Chat Completions requires a matching finish reason and `[DONE]`. Native Messages requires `message_stop`. Malformed, incomplete and parallel calls cannot trigger execution. A complete request with invalid file arguments can receive [one correction](docs/chat.md#when-a-turn-stops).
- A turn allows **32 tool calls** by default, plus a separate final answer. In the browser, open **Settings → Account → Agent limits** or the direct gateway account menu to change the limit or select **No limit**. An optional positive `limits.steps` in a file profile caps all model requests, including corrections and the answer. Omit it to rely on the tool count and other budgets.
- Each reply can use the context left after estimated input. For a cumulative input and output budget across all requests in a turn, set `limits.run_tokens`. With no value, there is no cumulative token cap. Older `limits.reply_tokens` and `limits.output_bytes` fields are accepted and ignored on upgraded providers. Under budget pressure it shortens older file previews before closing tools. It keeps the latest result and the original transcript. The last available call is for the answer. See [managed model budgets](docs/chat.md#model-budgets) and [answer recovery](docs/chat.md#when-a-turn-stops). Estimates use one token per four serialized bytes, rounded up. Provider counts appear separately when supplied. The larger of each count and estimate is charged after a call. The estimate cannot guarantee an exact provider token ceiling.
- The gateway keeps recent exchanges and reconstructs an extractive checkpoint of older turns from saved events. Label important lines with `Decision`, `Constraint` or `Pending` to preserve them. Other details may be shortened. Source numbers refer to event sequences. Checkpointing makes no extra model call. If the checkpoint and recent exchange cannot fit, start a new session with a shorter prompt.

### Run a separate provider

On Linux or macOS, the opt-in `provider` role handles one request over private standard streams and exits. It opens no listener, keeps no chat history and has no workspace or tools. The separate [`remote-provider` feature](docs/gateway.md#enroll-a-provider) lets a paired terminal select [`--provider gpu/chat`](docs/gateway.md#publish-profiles-and-pin-sessions) and stream replies through the enrolled provider. Only that provider needs the endpoint credential. The gateway keeps history and coordinates approvals, and the worker enforces its local policy. Direct profiles and the offline mock remain available. The provider enforces [shared call, token and concurrency limits](docs/gateway.md#set-quotas-on-b). See [provider recovery](docs/gateway.md#troubleshoot-and-roll-back) and [testing a provider](docs/provider-testing.md).

On the provider machine, use the owner-only file above and start a loopback model matching `chat`. Keep profiles, keys and trust anchors outside all worker roots. The operator selects one profile at launch. Anyone with access to the pipes can use that profile, so keep them private.

```sh
cargo build --locked -p symbioted --no-default-features --features provider
profiles="$HOME/.config/symbiote/models.json"
echo '{"version":1,"body":{"op":"describe"}}' \
  | target/debug/symbioted provider --profile chat --profiles "$profiles"
echo '{"version":1,"body":{"op":"prompt","text":"Reply with only the word GREEN."}}' \
  | target/debug/symbioted provider --profile chat --profiles "$profiles"
```

The [provider protocol](symbioted/src/protocol/provider.rs) uses one versioned JSON object per line, up to 64 KiB including the newline. Each invocation reads one request and loads the selected profile afresh.

- `describe` returns a `profile` with its name, model, destination class, origin, disclosure policy, configured features and context size. It makes zero inference calls. Review the destination before prompting.
- `prompt` accepts only nonblank `text` up to 4,096 UTF-8 bytes. The provider supplies the endpoint, authentication and limits. It sends no tool schemas even for a workspace profile. Collect `delta` text until `finished` reports usage.
- An `error` ends the request. Check its `code` for `invalid_request`, `profile_unavailable`, `limit_reached` or `inference_failed`. Discard partial text on error or premature EOF. A call may already have reached the model. Never retry automatically.

## Review an action

When the worker requests approval, the TUI replaces the chat with a review screen. Inspect the target, revision and diff or argument vector. Use **PgUp/PgDn** to scroll, **Ctrl+Y** to approve once, **N** to deny or **Esc** to cancel. Reviews default to five minutes. [Account approval settings](docs/chat.md#approval-profiles) can change the timeout for shared chats, including **No limit**. Waiting for your decision pauses the run timer. Closing a standalone client denies pending requests. In shared mode a paired client or signed-in browser for the same account and segment can resume the review until it expires. An approval cannot be replayed or inherited from chat history. Operations requiring independent confirmation are denied in standalone mode.

`patch` replaces one unique, exact substring. With both `read` and `patch` enabled, the model can also [edit several line ranges in one review](docs/gateway.md#reviewed-line-edits). Use **Ctrl+F** in the terminal to expand or collapse file excerpts and reviewed diffs.

Edits require an existing, owner-writable UTF-8 file up to 128 KiB. The worker takes an advisory file lock, stages the replacement in the same directory and verifies the reviewed revision again before atomic rename. Conflicting edits, links and replacements invalidate the review. The lock coordinates cooperating writers. Avoid concurrent external edits during the final check and rename. Replacement preserves ordinary mode bits. Extended attributes and ACLs are not copied.

The Linux runner accepts `["/usr/bin/python3","-BS","-m","unittest"]` with optional dotted test names. It probes for a working [Bubblewrap](https://manpages.debian.org/trixie/bubblewrap/bwrap.1.en.html) setup with user, PID, network, UTS, IPC and mount namespaces, `prlimit`, and a Debian-style system Python on x86-64 or ARM64. It stays hidden on macOS or when the probe fails. The sandbox sees a filtered read-only snapshot at `/src`, system Python and its runtime libraries, a minimal device tree and an empty private `/build`. It has a clean environment, no host network and no workspace sockets. Source snapshots are capped at 16 MiB and 4,096 directory entries. Use a small, trusted test workspace.

The runner stops at 20 seconds or 64 KiB of combined output, whichever comes first. It returns a head and tail preview, exit status and omitted byte count. The model can request contiguous byte ranges of up to 1,536 bytes from the latest output for 60 seconds during that run. **Esc** cancels the process tree. Cancellation cannot undo an applied patch. Shared workers can also configure [named Docker test runners](docs/gateway.md#named-test-runners) and opt into [repository search and reviewed file creation](docs/gateway.md#search-and-file-creation).

For private IPC, run `symbioted gateway WORKSPACE STATE_DIR --provider NAME --profiles FILE`. A named profile adds a `destination` reply after `opened`. A live `approval` reply carries the exact action, review, expiry and IDs. Respond with a `decide` command echoing `session`, `run` and `call` with a Boolean `approve`. The separate SQLite `approvals` table records the local actor, target, tool, argument digest, input and policy revisions, times, decision and outcome. A crash after approval can leave the outcome unknown. Check the file before requesting a new action.

## Inspect a worker

Press **Tab** in the TUI. Use **1–5** or the left and right arrows to switch sections, the up and down arrows to scroll, **R** to refresh and **Tab** or **Esc** to return to chat. Only the visible section refreshes, every five seconds. The current session keeps running while the panel is open.

For scripts, `info` prints a timestamped JSON report. The workspace defaults to the current directory. Omit `--section` for all five sections. This command starts a fresh local worker and leaves the chat database untouched. Its tool counters belong to that process. The TUI shows the counters for its own long-lived worker.

```sh
cargo run --locked -p symbiote -- info --workspace ./demo
cargo run --locked -p symbiote -- info --section system,gpus,network
```

| Section | Fields and limits |
| --- | --- |
| `system` | Hostname, OS, kernel, architecture, shell from `SHELL`, uptime, CPU model and cores, CPU utilization, load averages, memory, swap, workspace filesystem capacity, worker version, uptime and tool counters |
| `gpus` | Up to 16 detected devices with available model, utilization, core count, memory and temperature. macOS reads IOAccelerator statistics. Linux checks NVIDIA SMI and display-class PCI devices in sysfs. Shared-memory GPUs may have no separate VRAM total. |
| `software` | Worker tools and [known executables](symbioted/src/worker/inspect.rs) found in up to 64 absolute PATH entries. The check looks at file modes without running those programs. The list is limited to a curated set of tools. |
| `network` | Up to 32 interfaces, four addresses per interface, status, MTU, reported capacity in Mbps, cumulative bytes and sampled receive/transmit bytes per second. Capacity can be reported for a disconnected port. There is no internet speed test or network discovery. |
| `tasks` | Active worker tool count, process count and up to 32 processes ranked by CPU, then memory. Includes PID, name, state, runtime and resource usage. A process can exceed 100% CPU by using multiple cores. The TUI also shows the current session run. |

Each report includes `worker`, `sampled_at_unix_ms` and the requested sections. Missing sections were outside the query. Optional metrics that the host cannot report appear as `null` in JSON and a dash in the panel. An empty GPU list means the probes found no visible devices. Container and OS permissions affect visibility. Process arguments, environment dumps, executable paths and MAC addresses are excluded. Network addresses and process names can still be sensitive.

### Access for other local clients

The standalone TUI and CLI use the local owner's private connection. Each [query](symbioted/src/metadata.rs) names one worker and its requested sections. The gateway and worker each check their own grants. The entire query fails if any section is denied. Viewing the dashboard does not add data to chat events, SQLite history or model input.

### Worker details in the system prompt

For a named profile with `"outbound":"workspace"`, add only the desired features to the profile's `features` list. All three default to off.

| Feature | Worker details sent to the selected model |
| --- | --- |
| `worker_system` | OS, kernel, architecture, CPU, core counts, RAM, free workspace disk space and the shell name from `SHELL`, when available |
| `worker_gpus` | Detected GPU models, cores and memory capacity when reported. An empty list can mean detection is unavailable. |
| `worker_network` | Interface names, IPv4 and IPv6 addresses with prefix lengths, link state and speed when available. This can disclose private addresses. |

The local TUI grants inspection to the local owner. With private IPC, also append the corresponding grants, for example `--metadata system,gpus` after `--profiles FILE`. For a shared workspace see [gateway permissions](docs/gateway.md#worker-details-in-the-system-prompt).

The gateway samples once per turn and reuses the same [filtered snapshot](symbioted/src/agent/context.rs) on each model call. It limits the JSON to 2 KiB and skips the snapshot if sampling fails or the initial request lacks room. Hostnames, process lists, environment dumps and software inventories are excluded. The snapshot itself is absent from chat events, but the model can repeat details in its reply.

### Private inspection commands

For integrations, the `symbioted` standard streams deny inspection by default. The operator can allow specific sections when launching a trusted client connection. Keep these streams private. With a combined build, an inspection can be the first frame for a one-shot report or an additional command after opening a session.

```sh
cargo build --locked -p symbioted
echo '{"version":1,"body":{"op":"inspect","query":{"worker":"local","sections":["system","gpus"]}}}' \
  | target/debug/symbioted gateway ./demo ./private-state --metadata system,gpus
```

A worker-only integration can send the query directly. The worker returns a versioned report or a null body on denial.

```sh
echo '{"version":1,"body":{"worker":"local","sections":["software"]}}' \
  | target/debug/symbioted worker ./demo --metadata software
```

### Reading the responses

The [local protocol](symbioted/src/protocol.rs) uses one JSON object per line with a 64 KiB limit including the newline. An inspection request must name at least one section. Wait for the reply before sending another inspection on the same connection. Chat events can arrive while a sample is in progress.

| Interface | Successful inspection | Denied or unavailable |
| --- | --- | --- |
| `symbiote info` | The report is the entire JSON document | Nonzero exit status |
| `symbioted gateway` | `body.type` is `metadata` and `body.report` contains the report | `body.type` is `metadata_unavailable` |
| `symbioted worker` | `body` contains the report | `body` is `null` |

For a gateway connection that also needs chat, send an [open command](symbioted/src/protocol/chat.rs) first. Use `{"version":1,"body":{"op":"open","session":"latest","after":0}}` to replay the latest chat. The gateway sends `opened`, any events after the supplied sequence number, then `ready`. Only chat events advance the replay cursor.

Standalone mode has one worker named `local`. [Shared mode](docs/gateway.md#give-each-client-a-scope) uses the enrolled worker name and checks the selected account, client, segment and section on each query.

## What the worker can read

The owner selects one directory, identified as `local`. The worker resolves each component relative to an open directory descriptor. It rejects traversal, absolute paths, hidden entries, symlinks, multiply linked files, special files, other devices and [protected names](symbioted/src/worker.rs). Filename checks cannot identify secrets inside otherwise permitted files. These limits apply to file tools and sandbox snapshots. Full host commands use the worker account’s permissions.

| Operation | Bound |
| --- | --- |
| List | One directory, up to 256 entries inspected |
| Search | First literal match in a single UTF-8 file, query up to 128 bytes |
| Read | One-based starting line and 1–32 lines in a single UTF-8 file |

File scans stop after 8 MiB. Each line preview is at most 320 bytes and each serialized tool result fits in 2 KiB. The mock only needs search and read. The mock cannot write or run tests. Named profiles can request [reviewed actions](#review-an-action). Prompt editing remains disabled.

## Verify

```sh
python3 scripts/public_docs.py
cargo fmt --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked -p symbioted --test agent scripted_search -- --nocapture
```

The last command prints the actual mock requests for a deterministic 1 MiB log generated from the small demo. Token counts use a four-bytes-per-token estimate. The [gateway tests](symbioted/tests/gateway.rs) count provider invocations across cancellation, duplicates, disconnect and replay.

Build both binaries and run the local HTTP streaming, budget, approval and terminal fixtures. Set `SYMBIOTE_TOKENIZER=1` with Python's `tiktoken` installed for the reference token measurement. The Linux test uses an unprivileged, network-disabled Docker container with nested namespaces enabled.

```sh
rustup target add wasm32-unknown-unknown
npm --prefix web ci
npm --prefix web run build
cargo build --locked --workspace --features symbioted/remote-provider
SYMBIOTE_TUI=target/debug/symbiote SYMBIOTE_PROVIDER=target/debug/symbioted \
  python3 scripts/check-provider.py target/debug/symbioted -v
scripts/check-sandbox.sh
SYMBIOTE_TEST_PROVIDER=1 scripts/check-shared.sh
scripts/check-web.sh
scripts/check-phase7.sh
scripts/check-phase9.sh
```

If the worker omits the `test` tool, run `scripts/check-sandbox.sh` on Linux. The fixture enables `SYMBIOTE_SANDBOX_DIAGNOSTICS=1` to report failures from the worker’s sandbox probe on standard error. The probe runs a fixed Python command in an empty directory. A failed probe keeps the tool disabled.

GitHub’s Linux job loads a [dedicated AppArmor profile](scripts/ci-sandbox.apparmor) for the isolated worker, shared gateway and browser test containers. It permits Bubblewrap to construct a read-only root inside its own namespace. The job removes the profile afterward. Local checks use the host’s normal Docker policy by default.

The provider test reuses the separate role binaries for the [host configuration check](docs/hosts.md#check-the-configuration). It runs the same edit on one and three isolated Linux nodes with synthetic credentials. The shared rehearsal also exercises preferred hosts and subscription authorization with disposable fixtures. The [relay test](docs/relay.md#test-the-relay) forces all three connections through the relay, checks a reviewed edit, revokes devices and repeats private and standalone work with coordination down.

Run `SYMBIOTE_RELAY_SAMPLE_SECONDS=240 scripts/check-phase9.sh` to [measure relay traffic](docs/relay-traffic.md) over a full idle probe interval. It measures ingress and egress separately during setup, idle operation, a reviewed edit and a worker reconnect. Use the short [fleet check](docs/relay-traffic.md#run-the-fleet-check) during development.

To check an explicitly configured live model, run `python3 scripts/check-model.py target/debug/symbioted "$HOME/.config/symbiote/models.json" chat`. This sends one synthetic prompt in a fresh session with an empty workspace. Use a prompt-only profile.

On Linux, run the interactive check in a network-disabled container. It drives a pseudo-terminal, checks all five worker panels and the sockets of both processes, reopens the chat and compares stored events.

```sh
cargo build --locked -p symbiote
docker run --rm --network none -v "$PWD:/src:ro" -w /src \
  python:3.13-trixie python3 scripts/check-demo.py target/debug/symbiote
```

## Build a single role

```sh
cargo build --locked -p symbioted --no-default-features --features gateway
cargo build --locked -p symbioted --no-default-features --features provider
cargo build --locked -p symbioted --no-default-features --features remote-provider
cargo build --locked -p symbioted --no-default-features --features remote-worker
cargo build --locked --release -p symbioted --no-default-features --features worker
cargo tree --locked -p symbioted --no-default-features --features worker -e normal
rustup target add aarch64-unknown-linux-musl
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --locked --release -p symbioted --no-default-features \
  --features worker --target aarch64-unknown-linux-musl
```

The `remote-worker` feature adds the outbound TLS client and worker-local consent. The offline `worker` binary accepts one versioned tool request per line on standard input. For example, after the native release build, run

```sh
echo '{"version":1,"body":{"workspace":"local","action":{"tool":"list","path":"."}}}' \
  | target/release/symbioted worker ./demo
```

The gateway-only binary supports local replay via `symbioted gateway WORKSPACE STATE_DIR` on standard input and output. A combined build also runs the local worker. See the [chat protocol](symbioted/src/protocol/chat.rs) and [shared client API](docs/gateway.md#client-api).
