# Symbiote chat

Chat runs in Nexus, on the gateway’s local chat origin or at its configured Tailscale HTTPS origin. Chat uses credentials on the gateway or provider host. A gateway owner who [enables the provider editor](gateway.md#configure-a-model-provider) can send a key to the gateway from a trusted browser. The editor never reads saved keys back. The gateway authenticates users, pins the worker root and model destination, orchestrates inference and records the event stream. The selected worker enforces its local policy and executes workspace tools.

## Chat in Nexus

Run `./symbioted up` (or `.\symbioted.exe up` on Windows) on any machine and click the printed Nexus registration link to connect it to your [Nexus account](https://symbiote.nexus/). Use the **Machine** switcher above **Workspaces** to move between connected machines, attach project folders, configure workspace permissions and model providers (including **Share across fleet**), and start or reopen conversations. Standard email + password sign-in works out of the box, with an optional **Verified sign-in (Recommended)** or **Two-factor authentication required** policy in **Settings → Account → Sign-in and security**. Strict pairing remains available for independently configured gateways. Nexus streams the same session events and enforces the same local permissions as direct chat while the agent runs headless.

## Try the interface

With Node 24 and npm, run these commands from the Symbiote repository root.

```sh
npm --prefix web ci
npm --prefix web run dev
```

Open the loopback address printed by Vite. The demo uses sample sessions and streams an echo of new messages. It makes no inference calls and resets on reload. Open **Fix flaky integration tests** to see an approved test that failed, **Explain cosine similarity** to try math or **Agent activity** to inspect sample tool calls.

## Build the gateway

```sh
rustup target add wasm32-unknown-unknown
npm --prefix web ci
npm --prefix web test
npm --prefix web run build
cargo build --locked --release --workspace
```

Build the frontend before Cargo and rebuild both after changes. The gateway embeds the assets in `web/dist`, the passkey sign-in shell and the Rust WebAssembly client. A Rust-only build without the frontend bundle retains the review-only interface. Without the WebAssembly target, only sign-in and pairing are available.

To test approval profiles on macOS or Linux with Python Playwright and Chrome installed, run `python3 scripts/check-approval-profiles.py target/release/symbioted`. It uses a disposable local gateway, browser profile, workspace and synthetic provider.

Use the [shared gateway guide](gateway.md) for certificates, enrollment and permissions. Open the chat link from gateway or paired desktop client setup. For direct Tailscale access use the gateway’s trusted HTTPS origin. Sign in with a passkey and choose a segment from the account menu. **Pair a terminal** is available there too.

## Run a session

The gateway root opens the most recent accessible, unarchived conversation unless you start typing while it connects. An early draft opens in a new session. Confirm the workspace and model before sending. A link to `/#new` starts with a blank draft after sign-in. The browser consumes that fragment locally. Following the link does not send a prompt or create a session. To share a link to a blank draft, append `/#new` to the HTTPS origin configured in `gateway.json`. Each user signs in with their own account.

- Select a workspace to choose the folder for a new session. Use **Create collection** to organize sessions within that workspace. Removing a collection leaves sessions and files untouched. The account menu can start an ungrouped session.
- On Nexus-managed machines, the owner can choose **No workspace** before adding any folder. The model sees the conversation and any text you attach. The agent sends no tools, and the session has no folder, commands, diagnostics or collections.
- Save a provider once under **Machine settings → Model providers**. The owner can select it in every current and future workspace on that machine. **Share across fleet** controls availability on other machines. Teammate access remains explicit under **Access**.
- After upgrading, previously restricted private providers are also available in every folder. Review the provider’s data permissions before using it with sensitive files. Existing conversations keep their original target. Older agents and independently configured gateways still use explicit folder assignments.
- If the machine can’t read a saved key, open **Manage providers → Edit**, enter a replacement key and save. In Nexus, wait for **Fleet** before looking for a shared model on another machine. Discovery can take a few more seconds.
- If the selected folder disappears, a blank new session can use another available folder. An unsent draft stays in place until you choose a workspace. Check the selected model before sending.
- Choose the model and optional workspace below the message. Inspect the origin, billing owner, disclosure policy and capabilities before sending. Changing an existing session’s destination opens a new draft. **Enter** sends and **Shift + Enter** inserts a line break.
- The paperclip, paste and drag-and-drop accept up to eight attachments. UTF-8 files become prompt text, including their names. The entire prompt must fit in 4,096 UTF-8 bytes. File text is stored in history and visible to authorized readers. This does not write files to the worker.
- An [image-enabled enrolled provider and image grant](gateway.md#send-a-png-and-reuse-context) allow one PNG, JPEG or WebP per turn. The browser decodes one frame, flattens transparency onto white, scales down to the gateway dimensions if needed and strips metadata. Preview the converted image by clicking the chip. The input limit is 8 MiB and the resulting PNG must fit in 2 MiB. The provider receives it on every call in that turn. The image is absent from replay and downloads.
- **Agent activity** shows gateway events and tool results. Thinking indicates an active turn waiting for a response. If the provider includes a leading `<think>` block in its public text, expand it separately. **Session details** shows usage and authorized worker inspection. The square button requests cancellation. A request for approval shows the live target, command or diff and keeps its deadline across browser reloads.
- **Search sessions** searches the current segment’s recent titles, workspace names, model selectors and IDs. Use session options to rename, pin, archive, move between collections in a workspace or download the visible history. Sharing requires owner and manage access. Titles and collections stay private.
- Assistant messages support Markdown, fenced code, tables and LaTeX with dollar or backslash delimiters. Marked supplies tokens to Solid components. KaTeX emits MathML in untrusted mode. Raw HTML, remote images, unsafe links and tool output stay inert.

The gateway returns up to 256 recent sessions. The browser keeps the latest 200 activity entries after merging adjacent text fragments. Chat history stays on the gateway. Nexus keeps a non-exportable browser key and the approved gateway fingerprint in site storage. It also remembers the selected gateway in the tab. No action is queued or automatically resubmitted after a disconnect. If sending was interrupted, verify the session before trying again.

## Approval profiles

Choose **Approval profile** beside the model and workspace in the composer. Change it between turns. In a shared session, each contributor controls their own messages. The chat shows who switched profiles, when they switched and which profile applied to each new turn. Only the person who started the turn can respond to a live request.

| Profile | Behavior for available tools |
| --- | --- |
| **Restricted** (initial default) | Allow reads. Ask before each edit, test, command, web request or change to reply preferences. |
| **Read Only** | Allow workspace reads and searches. Hide and block the other actions. |
| **Unrestricted** | Follow configured command approval and reply preference rules. Review each file change, test and web request. |
| **Turbo** | Let the model act without approval prompts. Automatically approve each available action and show the decision in history. |

Use **Settings → Account → Approval profiles** in Nexus or **Approval profiles** in the direct gateway account menu. Pick a default for new chats, duplicate a preset or create a custom profile. Custom profiles can block individual tool categories, require review, follow configured rules or automate actions. Commands can also use one approval per task when the configured policy allows it. Reads can be allowed or blocked. Changing a default, editing a template or deleting it leaves existing sessions on their saved revision. Choose the new revision in the composer to adopt it.

**Approval timeout** defaults to **5 minutes** per request. Choose a duration from 30 seconds to 24 hours, or **No limit**. The setting applies to your next message in any chat. Each pending request keeps its original deadline, even across browser reloads. An expired request cannot run. With No limit, the turn waits until you decide, cancel or lose access, or the gateway stops. Waiting pauses the run timer. Tool execution and independent worker consent still have their own limits.

**Turbo can modify files, launch commands and send data to external services without asking.** Host commands can reach credentials and files outside the workspace. Setting Turbo as the account default requires confirmation. Turbo and explicit auto-approval rules can approve enabled actions even when the configured command mode says to ask every time. Workspace access, model capabilities, grants, tool limits and revision checks still apply. If the worker requires independent consent, a no-prompt action is blocked. Disable a tool at the workspace to make it unavailable across profiles.

Requests appear inline. Expand a pending request to inspect its exact inputs. After the decision, the same entry shows the action, workspace, actor, profile, decision time and outcome. Approval and execution can have different results. An approved command can fail, or its outcome may be unknown if the connection drops. The approval history and its Markdown export exclude raw inputs and diffs. Ordinary messages and tool outputs have their usual visibility. **Load earlier history** extends the visible window used for the download.

The selector appears for workspace chats on updated gateways. Older sessions without a personal selection start with Restricted on the first web submission. Terminal and native mobile clients honor an existing selection and otherwise retain their configured behavior. Upgrade workers together with the gateway for no-prompt execution.

## Model budgets

In the provider editor, **Context tokens** limits a single request including its reserved reply. **Run tokens** limits cumulative input and output for one user turn. Leave it blank to follow the context setting, as older profiles do. Repeated instructions, schemas and earlier results count again on each model call. **Calls per run** defaults to eight and includes the final answer. Changing a budget does not change the destination of an existing chat. Older agents omit these controls.

For a fleet-shared profile the hosting machine counts one unit for each local user turn and one for each incoming fleet inference, including follow-ups, against one UTC daily allowance. An unshared profile keeps the per-actor daily turn allowance. Streamed usage, when supported, lets the gateway reconcile estimates against provider-reported counts.

## Workspace tools and model responses

The agent offers a tool only when the connected worker, workspace policy, user grants and model profile permit it. A prompt-only profile or **No workspace** sends no tools.

| Worker tools | Availability |
| --- | --- |
| `list`, `read`, `search` | Enable file reads for the provider. List a directory, read up to 32 lines or find the first literal match in a file. |
| `grep` | Opt in alongside file reads to search below a directory for a literal string. Results include relative paths and line numbers. A truncated result can be narrowed to a subdirectory. |
| `create` | Opt in alongside patch access to propose a new file in an existing directory on macOS or Linux. Creation refuses to overwrite an existing path. |
| `patch` | Replace one exact match in an existing file on macOS or Linux. |
| `test` | Run Linux Python unit tests or [named Docker test runners](gateway.md#named-test-runners) configured on the worker. |
| `shell`, `powershell`, `sandbox` | Select one [command mode](gateway.md#agent-commands). Each command starts a fresh process. Unix uses `/bin/sh`, Windows uses Windows PowerShell and the disposable container uses `/bin/sh` in `/work`. The [worker's reported shell](gateway.md#worker-details-in-the-system-prompt) may differ. |
| `web_search`, `fetch_page` | [Gateway web tools](operations.md#gateway-web-tools) require a hosted workspace profile. Restricted shows the exact query or URL for each request. Search returns excerpts and URLs. Fetching a page requires a separate call. |
| `range` | Read up to 1,536 contiguous bytes of command or test output. Long previews show both ends and the omitted byte range. |

Providers saved in the browser can stream a progress message before requesting one tool. Open **Agent activity** to see the message, call and result. Only a complete, validated structured request can run. A missing stream terminator stops the call. An unknown action outcome includes the call ID so you can check it before repeating the action.

### When a turn stops

The gateway allows one correction per turn for a complete, recognized file, range or web search request with invalid arguments. The first call counts toward the budget and never reaches the worker or search service. Malformed streams and unapproved changes stop without an automatic retry. If a sequence of up to three read calls repeats with identical results, the next call asks for a final answer without tools.

Later turns mark unfinished replies and can carry short, permission-filtered action outcomes. These include whether a change was applied and whether a command exited successfully. If the gateway cannot confirm the outcome of an action, it restricts the session to reads. Check the call ID and verify the workspace or external destination before starting a new session for further changes.

The model server controls reasoning. The provider editor sends no reasoning switch or effort level. The inference host can reuse tool IDs, a tool preamble, `reasoning_content` and Gemini thought signatures within one turn. Private continuation fields stay in memory on that host and are excluded from the transcript. Remote hosts release this state after a final response or after ten idle minutes. A separate `reasoning` field is ignored. Leading `<think>` text sent as ordinary message content is part of the transcript.

See the [isolated browser rehearsal](windows-and-wsl.md#browser-checks) for Chromium and WebKit checks and [licenses](../web/licenses.txt) for the bundled assets.
