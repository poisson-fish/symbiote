# Shared agent and gateway

## Upgrade the agent protocol

Upgrade Nexus, the gateway, provider publishers, workers and chat clients together. This release changes tool, event, queue and fleet messages without negotiating support with older agents. A mixed fleet can reject commands or disconnect. Finish or cancel active work, back up the gateway state and provider usage journals, then restart the upgraded components. Reload open chat tabs to pick up the matching WebAssembly client.

The gateway records parent and child sessions, request IDs and final states in SQLite. After an interruption, check the conversation, worker journal and any outstanding actions before issuing new instructions. Reusing a submitted request ID identifies the previous run. Generating a new ID starts a new action. Never repeat an uncertain write just to recover its result.

### Delegating from a shared gateway

The model can discover and inspect eligible workers with `list_workers` and `inspect_worker`. For a focused task, `spawn_agent` creates a separate conversation on the selected workspace. `agent_status` returns its state, `wait_agent` collects results, `send_agent_message` continues the linked history and `cancel_agent` stops that child. The authenticated owner can use the `agents` command with the parent session ID to list linked conversations. Only the parent can delegate. A child cannot create grandchildren or turn its own text into a delegation grant.

At the default provider setting, send `allow_delegation: true` only when the user explicitly enables delegation for that submit or revise command. The next turn defaults to off. At settings 0 and 1 the parent waits for each child to finish before it continues. A child waiting for approval leaves inference capacity available to other conversations. The parent and children share the turn's tool, time and inference budgets, with an allowance kept for the parent to report the result.

In a paired terminal, press **Ctrl+G** before Enter to allow delegation on the next turn. Press **Ctrl+A** to list or refresh the child IDs, states and summaries. Press Esc to return. Open a child in a second terminal with `symbiote shared --client "$C" --session UUID` to follow its activity and decide an individual approval. You can send new instructions there once the parent finishes.

In Nexus, open **Machine settings → Sharing & Security** on the destination. **Allow system inspection by my agents** and **Allow remote agent sessions** start off and require separate confirmations. Only machines belonging to the same team owner on the same team can use them. Sharing a provider does not give agents access to a machine's workspaces.

## Connect a machine in Nexus (recommended)

Every machine runs the same unified Symbiote agent binary (`symbioted`). One command initializes private state, starts the headless agent, and links it to your [Nexus account](https://symbiote.nexus/):

```sh
./symbioted up
```

In Windows PowerShell:

```powershell
.\symbioted.exe up
```

Optional flags: pass a custom state directory or `--dir PATH` (defaults to `~/.symbiote`), and `--root DIR` to limit which directory tree Nexus may browse when attaching folders (defaults to `$HOME`).

1. **Click the registration link.** On first start, `symbioted up` prints a one-time registration link (`https://symbiote.nexus/#connect=gateway.<cert>.<claim>`). Open it in your browser, confirm your team and machine name, and select **Connect agent**. The single-use claim secret stays in the URL fragment and is redeemed inside the end-to-end encrypted inner TLS tunnel to bind your Nexus owner account automatically.
2. Choose **No workspace** to chat with a configured model without giving it access to a folder. Use **Workspaces → Add folder** in chat or Machine settings to attach an existing folder. To create one, choose a parent directory, click **New folder**, enter a folder name and optional workspace label, then verify **Create and attach**. Nexus selects the new workspace. It starts read-only with commands disabled unless you explicitly enable edits or tests. The parent must be under the agent’s browse root (your home directory or `--root`). Hidden and protected paths, existing names, and overlaps with other workspaces are rejected. You can rename, pause, resume, or disconnect folders independently. Disconnecting a folder retires its identity and grants while leaving files on disk untouched.
3. Select a folder under **Workspaces** to toggle reviewed file edits (`patch`), isolated Python tests (`test`), Docker sandbox or full host commands (`ask`, `task`, or `unattended`), and live diagnostic sections. Changes apply live without restarting the agent manually.
4. Open **Model providers** to add local (Ollama, LM Studio) or HTTPS API providers. The owner can use each saved provider with or without a folder. Provider permissions and the selected folder’s policy both apply. Credentials and local endpoints stay on the hosting machine. Toggle **Share across fleet** on any provider to make it available to every other connected machine in your Nexus team over pinned peer-to-peer mTLS (`PEER_DIAL`) through the Nexus relay.
5. **Security and teammate access.** Standard email + password sign-in works by default. Under **Settings → Account → Sign-in and security**, Nexus recommends adding a passkey, Google/GitHub sign-in, or authenticator app, and lets you switch **Agent sign-in requirement** to **Verified sign-in (Recommended)** or **Two-factor authentication required**. Under a machine’s **Access** tab, you can also enable **Require verified sign-in for this agent** and grant teammates access to specific workspaces, models, and command permissions.

On macOS 14+, the optional menu bar app (`scripts/package-desktop.py`) wraps `symbioted shared desktop ~/.symbiote-desktop`, opens the same one-click registration URL automatically, and offers a native OS folder picker alongside the in-browser folder picker. For maintainers, check a local universal build with `python3 scripts/check-desktop.py target/desktop/Symbiote-local.zip`. Pass `--identity` with a Developer ID Application identity, notarize, and staple before staging on Nexus.

## Standalone installations

For offline, LAN, or Tailscale deployments without Nexus, Symbiote also supports standalone gateways. The combined build hosts chats, shares local workspaces, and configures model profiles. See [Windows and WSL 2](windows-and-wsl.md) for Windows-specific setup and limitations. A session selects one segment, workspace root, and model destination. Reopening it keeps that selection. Use a fresh session for another workspace or segment. Start a turn in the terminal or [browser chat](chat.md).

For a disposable rehearsal with no account setup, see [Verify](../README.md#verify). The instructions below describe a persistent standalone deployment. Use only machines and directories you are authorized to share.

For optional [web tools, attended desktop control and file transfers](operations.md), enable only the corresponding grants and settings. [Installation and recovery](operations.md#build-and-install) cover the user services and packaged binaries.

## Choose a connection

Use matching builds across your machines and terminal clients. Back up private state before upgrading. Existing [Tailscale installations](#prepare-the-private-network) can keep their settings. For managed remote access, run `./symbioted up` and connect through [Symbiote Nexus](https://symbiote.nexus/).

| Mode | Where to use it | What to provide |
| --- | --- | --- |
| Nexus managed (`symbioted up`, default) | Remote access across machines & fleet-wide models | Click the printed registration link and sign in to Nexus. All devices connect out over HTTPS. |
| Local only (`setup-gateway`) | Chats and workspaces on this computer | Owner name. No network account. |
| Local network (`setup-gateway`) | Multiple computers on a trusted LAN | Owner name and a private interface from the list. No network account. |
| Tailscale (`setup-gateway` or manual) | Existing tailnet | Owner name, Tailscale IPv4, trusted HTTPS name and certificate files. |

Local only limits shared connections to loopback. Local network listens for mutually authenticated connections on the selected private IPv4 interface. Limit firewall access to trusted peers on the worker port (9443) and the generated chat port in `gateway.json`. Keep the interface address stable. Neither mode contacts Nexus. Network selection does not change a model's endpoint, workspace permissions or optional web tools.

## Guided setup (standalone / offline)

For Nexus-managed machines, use `./symbioted up` above instead. Use guided local setup when you want **Local only**, **Local network**, **Tailscale**, or a **strictly paired** offline gateway. Keep state, binaries, key files, and service definitions outside every shared folder.

1. **Start gateway setup.** Run `./symbioted shared setup-gateway ~/.symbiote-gateway` or, in PowerShell, `.\symbioted.exe shared setup-gateway "$HOME\.symbiote-gateway"`. Open the printed link once on that computer. Setup closes after 15 minutes. Enter the owner, choose a connection and select **Create gateway**. Keep the owner invitation for passkey registration. For Tailscale only, [prepare the private network](#prepare-the-private-network) and install the matching HTTPS files before creating the gateway.
2. **Add local workspaces.** Expand **Workspaces on this machine**, choose a unique name and folder for each project, and click **Add workspace**.
3. **Choose a model.** Start with the offline `mock` or [configure a provider](#configure-a-model-provider).
4. **Grant access and start.** Select **Account access**, the account, segment, workspace, and profile. Leave agent commands off for read access, or [configure commands](#agent-commands). Select **Save account access**, then start the gateway. For local chat, select **Open chat** or **Open local chat** and register a passkey with the owner invitation.

For later starts of a standalone gateway use `./symbioted shared serve ~/.symbiote-gateway`. Rerun `setup-gateway` to change local settings or refresh an unclaimed owner invitation. Keep each state directory and all credentials outside the shared roots.

### Use the gateway as a worker

In Nexus-managed mode (`symbioted up`), every attached folder automatically runs an isolated in-process workspace worker managed directly from Nexus (**Workspaces → Add folder**). In standalone `setup-gateway` mode, expand **Workspaces on this machine** to attach local folders. Each folder gets a private identity, policy, and journal without another listener or registration. The owner receives read access and the offline `mock` in `lab`. For standalone gateways, grant additional models under **Account access**. On managed agents, saving a provider under **Model providers** makes it available in all of the owner’s workspaces.

### Configure a model provider

**Live browser settings.** The gateway owner can opt in when creating a gateway. For an existing installation, stop it, open local setup, select **Model providers → Manage API providers from chat and Nexus → Save browser access**, then restart. Use a trusted browser and Nexus site. Any browser authenticated as the gateway owner can then configure hosted HTTPS and gateway loopback routes for workers the owner already has permission to use.

1. Open the model picker in chat and select **Manage providers**, or connect to this gateway on an updated Nexus site and open its gear menu → **Model providers**.
2. Choose **Add provider**. Select a preset or **Custom · OpenAI-compatible**. Enter the profile name, the exact model ID and an API key if required. Use a streaming Chat Completions endpoint ending in `/v1` or the full `/chat/completions` path. For native Anthropic [Messages streaming](https://platform.claude.com/docs/en/build-with-claude/streaming) choose the Messages preset or a full `/v1/messages` URL. It uses an API key, one [tool call](https://platform.claude.com/docs/en/agents-and-tools/tool-use/handle-tool-calls) at a time and no extended thinking blocks. Keep credentials out of URLs. For Ollama and LM Studio, loopback means the gateway computer.
3. Check the destination, context size, optional run budget, daily run count and workers. Turn on usage reporting only for endpoints supporting streamed usage. Enable reads only if the model supports tool calls and may receive workspace data. Save, then select the profile in a new session.

Browser profiles have a `web-` prefix and belong to the owner's account and segment. Changes take effect immediately and can interrupt a running turn. Leave the key blank on edit to retain it. Use a new profile for a different endpoint. Removing a profile or changing its destination details leaves earlier sessions read-only. Turning off browser management disables these routes. Account recovery retires the old identity's browser profiles and keys.

**Maximum concurrent requests** controls admission on the machine hosting the provider. Set `max_concurrent_requests` alongside `model` in a file-based profile or use the numeric field in the provider editor. The setting applies to ordinary chats and to parent and child inference requests using that profile.

| Setting | Simultaneous model requests | Delegation |
| --- | ---: | --- |
| 0 (default) | 1 | Requires an explicit user request or confirmation |
| 1 | 1 | The agent may delegate automatically and children run in sequence |
| 2–32 | Configured value | The agent may also run children in parallel |

Busy profiles queue requests. A queue notice means the call is waiting for capacity. Cancelling before admission consumes no inference call. Requests already running can finish when you lower the limit. New requests wait until there is room under the revised limit. Editing this field alone keeps the existing conversation destination. Daily quotas, token budgets and transport limits still apply.

**Private gateway setup.** To use a key file, private CA, pinned tailnet address, another account or command tools, add a local profile under **Model providers** while stopped. Set account access separately. Local profiles stay under gateway administration. [Advanced profile settings](../README.md#connect-a-model) remain available. Pasted keys are stored in private files on the gateway. Protect the whole gateway directory, including backups.

#### ChatGPT plans and Google AI subscriptions

**ChatGPT.** On a personal, locally run gateway, open **Model providers → Personal ChatGPT plan → Continue with ChatGPT** while stopped. Authorize eligible plan use in the browser on that computer. Return to setup, select **Check connection**, choose an available model and **Save ChatGPT profile**. Grant the owner access to `chatgpt` on the intended worker and start the gateway. Use **Sign out** to disconnect. This setup supports one registration for the owner. Protect `chatgpt.json` and keep `chatgpt-host` unique to this installation.

This route uses the [OpenAI plan usage flow](https://developers.openai.com/siwc/token-sharing-open-source) for personal use. It sends conversation content without worker tools and never falls back to an API key. Check [plan limits](https://chatgpt.com/settings/usage). Use the OpenAI preset for separately billed API access. Check OpenAI's eligibility requirements before offering a paid or remotely hosted integration.

**Gemini.** [Eligible Google AI subscribers](https://developers.google.com/profile/help/benefits) can claim developer credits and apply them to the Cloud Billing account for their project. Create a [Google AI Studio key](https://aistudio.google.com/apikey) for that project and choose **Google Gemini**. This uses the [Gemini API compatibility endpoint](https://ai.google.dev/gemini-api/docs/openai). A Google sign-in to Nexus does not provide model credentials. Usage outside applicable credits may incur charges.

### Chat in Nexus

Use a unified agent (`symbioted up`) and Nexus site with browser chat support. You can type while chat connects or reconnects. Drafts stay in memory in this tab. Send becomes available after the agent confirms access and the selected destination. Check the session before retrying an interrupted send. The agent connects out to Nexus — no inbound port or desktop chat client is required.

1. Run `./symbioted up` (or `.\symbioted.exe up` on Windows) on your machine and click the printed registration URL (`https://symbiote.nexus/#connect=...`).
2. Review the machine name and metering notice, then click **Connect agent**. Your Nexus owner account is linked automatically inside the encrypted inner TLS tunnel, and any authenticated Nexus browser session for your account can manage workspaces, permissions, and model providers live.
3. **Sign-in security policy.** Standard email + password sign-in works out of the box. Under **Settings → Account → Sign-in and security**, Nexus recommends adding a passkey, linked Google/GitHub sign-in, or authenticator app, and offers a 3-tier **Agent sign-in requirement** (`Standard`, `Verified sign-in (Recommended)`, or `Two-factor authentication required`). You can also enable **Require verified sign-in for this agent** per machine under its **Access** tab.
4. **Teammates & fleet models.** Enable team visibility on the machine and grant teammates access to specific workspaces, models, and command limits under **Access**. Toggle **Share across fleet** on any model provider to make it available across every connected machine in your team over pinned peer-to-peer mTLS.

**Strict pairing (standalone gateways).** Independently configured `setup-gateway` installations still support strict per-browser pairing (`Browser chat → Strict browser pairing` → `sym1-web-...` code redeemed in Nexus). Each key lasts 30 days. Revoke individual `nexus-browser` or `nexus-account` grants with `./symbioted shared clients DIR` and `./symbioted shared revoke-client DIR ID`.

Both modes encrypt chat traffic to the agent inside the relay. Nexus sees routing, timing and traffic volume and supplies the website code. Use a trusted browser and Nexus service. The agent keeps history and enforces permissions.

### Chat from another computer

For **Local network** or an optional **Nexus relay** desktop client, use the full Symbiote build on the computer running the browser.

1. Run `./symbioted shared setup-client ~/.symbiote-client` or `.\symbioted.exe shared setup-client "$HOME\.symbiote-client"` in PowerShell. Open its private setup link.
2. In gateway setup, open **Pair a machine or chat client**. Compare the request check with the client and approve. Return the approval to the client and compare the check again. A chat client shares no project folder.
3. For Nexus, register this client with the same gateway in Nexus. Start the client and choose **Open chat**. Use a gateway passkey or an unclaimed gateway invitation. A Nexus sign-in never grants account access by itself.
4. Later, run `./symbioted shared browse ~/.symbiote-client`. Keep the helper running. For a paired terminal, use the printed chat link as `--origin` and omit `--ip`. Native phone clients still require direct HTTPS.

The browser opens a unique `http://sym-….localhost` origin on loopback. Use a browser with localhost passkey support, such as Chrome. Keep the generated hostname and port unchanged. A remote client carries that HTTP connection inside mutually authenticated TLS pinned to the approved gateway. The LAN socket requires client authentication before processing HTTP. Nexus sees public link identities, presence, timing and traffic volume. Customer devices terminate the inner encryption and retain their keys. No port forwarding or system trust-store change is needed.

With Nexus, normal startup opens only the local chat listener. Use `shared serve DIR --headless` to run without any inbound gateway listener. On LAN this flag suppresses only the local browser listener. If the gateway is offline, verify enrollment and connectivity to the same Nexus service on both machines. The relay never falls back to a direct connection. To revoke a client, remove it from Nexus if applicable and run `shared relay-revoke DIR/link CLIENT_LINK_PIN` on the gateway. Revoke its gateway account sessions separately.

### Existing installations

A missing `network` field in gateway and worker state keeps the original Tailscale restrictions. Guided setup saves `local`, `lan`, `nexus` or `tailscale` in new state. The gateway pins its origin. Use fresh state and pair again to change origins. Preserve the old directory and history. The Tailscale setup still supports an optional [self-hosted private relay](relay.md) with operator-supplied pins and the original `--relay` and `--relay-only` options.

Never share the setup URL or expose its loopback port. A local session has administrator access to that state directory. On a headless host use a trusted SSH tunnel bound to the same loopback port on your computer, or use the manual instructions below. If you lose a link, stop the setup process and run it again. Existing keys are retained.

## Prepare the private network

The remaining manual networking examples use Tailscale. Install it on the participating hosts only for this mode. Use the gateway's actual Tailscale IPv4 address from `tailscale ip -4`. The example address `100.64.0.42` and DNS name `gateway.example.test` are placeholders. Both listeners bind only that IPv4 address. An unavailable bind fails startup. The TUI pins the HTTPS hostname to this IP. The browser needs DNS that resolves the hostname to the gateway.

Review the complete tailnet policy, including any existing allow-all rules. Adapt these [Tailscale grants](https://tailscale.com/docs/features/access-control/grants/grants-explained) to your groups and tags. Check both allowed and denied paths using [policy examples](https://tailscale.com/docs/reference/examples/grants). Clients need only the HTTPS port. Workers and [providers](#enroll-a-provider) use only the mutual TLS port. Grant each provider host access to that port separately.

```json
{
  "grants": [
    {"src":["group:symbiote-users"], "dst":["tag:symbiote-gateway"], "ip":["tcp:8443"]},
    {"src":["tag:symbiote-worker"], "dst":["tag:symbiote-gateway"], "ip":["tcp:9443"]}
  ]
}
```

In Tailscale mode the gateway terminates TLS directly. Keep public forwarding, Funnel and LAN listeners off. The IPv4 range check cannot establish which interface owns a route. Verify the route and policy yourself. Forwarded user headers convey no Symbiote authority.

For [browser chat](chat.md#build-the-gateway), run `npm --prefix web ci`, `npm --prefix web run build` and `rustup target add wasm32-unknown-unknown` before `cargo build --locked --release --workspace`. Without the frontend build, the browser retains the review-only interface. The gateway embeds the Rust web client when that target is present. Without it the build warns and the browser supports sign-in and pairing only. Examples assume the binaries are on your PATH. For a small outbound worker use `cargo build --locked --release -p symbioted --no-default-features --features remote-worker`. The `worker` feature alone retains offline stdio operation.

## Start the gateway

Use a dedicated non-root service account. All administration uses local filesystem access under that account. Keep service state, model secrets, browser credentials and paired client files outside every exported workspace. On Unix, use directories with mode 0700 and files with mode 0600. On Windows, let setup create the owner-only directory. The database, journal and history are plaintext.

```sh
umask 077
G="$HOME/.symbiote-gateway"
symbioted shared identity "$G" 100.64.0.42
symbioted shared bootstrap "$G" ari
symbioted shared invite "$G" sam
```

The first command creates `identity.key` and `identity.pem` for the mutual TLS listener and prints the SHA-256 fingerprint of the certificate. Keep the key on this host. Each account command prints a confidential, one-use invitation valid for ten minutes. Deliver it privately to that user. Bootstrap creates the first owner once. Every account starts without grants.

Install a browser-trusted certificate chain and matching private key for the HTTPS hostname as `$G/https.pem` and `$G/https.key`. Use PEM format. Keep the same canonical HTTPS origin for every sign-in. The gateway pins that origin in its database. Save this example as `$G/gateway.json` after substituting your address and hostname.

```json
{
  "ip": "100.64.0.42",
  "origin": "https://gateway.example.test:8443",
  "workers_port": 9443,
  "profiles": {
    "mock": {"owner": null, "daily_runs": 100}
  }
}
```

Run `symbioted shared serve "$G"` in the foreground. A second instance cannot claim the same state. Use a separate local shell for administration. Restart to reload gateway settings or TLS files.

To enable a real model, add its name to `profiles` with an explicit account owner such as `"owner":"ari"` for a personal key or `"owner":null` for a shared profile. Put the corresponding [model definition](../README.md#connect-a-model) in `$G/profiles.json`. Use separate definitions and private secret files for different users. Each profile also needs a `model-NAME` grant. The quota counts accepted turns per actor and profile per UTC day, including cancelled turns. Duplicate request IDs do not spend another turn. The model's own token and time limits also apply. A changed destination requires a new chat. The built-in mock needs no model file.

For a gateway using only enrolled providers, omit `profiles` from `gateway.json`. To run more roles on the same machine, give each its own state and identity. [Choose the roles](hosts.md#choose-the-roles) covers combined and single-role builds.

## Enroll a worker

To enable optional independent consent, use a different non-root account from any co-hosted gateway. Independent consent relies on the OS protecting the worker's files and socket from the gateway. A same-address, same-account deployment fails the independent-consent check. The check uses the Unix UID or a short identifier derived from the Windows account SID. A malicious gateway's account claims cannot establish isolation.

```sh
umask 077
W="$HOME/.symbiote-worker"
symbioted shared identity "$W" alpha
```

Transfer only the public certificates through a trusted channel. Place the gateway identity certificate at `$W/gateway.pem` and give the gateway administrator the worker identity certificate as `alpha.pem`. Compare each printed fingerprint independently. On the gateway, issue a ten-minute invitation for exactly that worker and fingerprint.

```sh
symbioted shared enroll "$G" alpha alpha.pem WORKER_FINGERPRINT
```

Save the invitation alone in `$W/invite` on the worker. It is deleted after the gateway acknowledges enrollment. Put the following configuration in `$W/worker.json`. Set an absolute directory and replace the example gateway address and fingerprint. For a read-only demo, point the directory at a copy of [demo](../demo).

```json
{
  "gateway": "100.64.0.42:9443",
  "fingerprint": "GATEWAY_FINGERPRINT",
  "worker": "alpha",
  "label": "Example",
  "workspace": "/srv/example",
  "sections": ["system"],
  "patch": false,
  "test": false,
  "execution": "disabled",
  "approval": "ask",
  "independent": false
}
```

Start `symbioted shared connect "$W"`. The worker checks the gateway certificate and initiates an outbound mutual TLS WebSocket. It advertises the configured workspaces and offers no inspection sections by default. If a folder is unavailable at connect time, its existing history and grants stay in place. Reconnect after restoring the folder. The local [path policy](../README.md#what-the-worker-can-read) applies to workspace tools and the sandbox snapshot. Full host commands have the worker account’s filesystem access. Keep protected material out of the tree. Changes to the policy file end the connection and cancel the current job. Replace the file atomically. If the new settings are invalid, correct them and restart the worker.

Every patch or test needs gateway approval. Set `independent` to true to require a second decision for every such action. While the worker is awaiting consent, run `symbioted shared consent "$W"` **on that worker**. Inspect the actor, target, exact request and diff or command. Type `YES` once to allow it. All other answers, a missed deadline and a lost connection veto it. A compromised gateway can exercise any delegated access within the worker's limits. Only enable the tools you intend to delegate.

Repeat enrollment with a new directory, identity, name and invitation for another worker. For key rotation, generate a fresh identity in a separate private directory. Use `symbioted shared rotate "$G" alpha NEW_CERT NEW_FINGERPRINT`, stop the old worker, replace its two identity files and install the new invitation. Keep its journal and root. Rotation closes the old connection. Use `symbioted shared unpair "$G" alpha` to remove the identity and its grants. Re-enrollment starts a new binding.

## Worker details in the system prompt

Choose the [worker details](../README.md#worker-details-in-the-system-prompt) that the selected model may receive. In Nexus, enable the matching **Live diagnostics** under the workspace permissions. In the provider editor, select the details under **Worker details in the system prompt** and open a new chat. **No workspace**, mock and prompt-only sessions receive no snapshot.

For file configuration, set `"sections":["system","gpus","network"]` in the selected worker's policy and add `"worker_system"`, `"worker_gpus"` and `"worker_network"` as needed to the workspace model's features. Grant the matching inspection sections to the initiating account. For example, to share system and GPU details only, run

```sh
symbioted shared grant "$G" ari lab alpha inspect-system,inspect-gpus
```

For an enrolled or fleet provider, also grant `worker-context` on the gateway for that account, segment and worker. This permits sending the selected sections to eligible remote providers. Upgrade both ends before enabling new features. Review the destination before starting a session.

The gateway uses only granted sections and checks the worker's reply against the requested sections and identity. Each section sent becomes a required inspection grant for everyone reading the chat, including the owner. Losing one of these grants blocks access to that history. Start a new chat to continue with fewer permissions.

## Agent commands

This preview adds one command tool to an enrolled worker. Use matching builds on the client, gateway, worker and any remote provider. The default is **Off**. The offline mock and standalone mode do not run agent commands.

| Worker setting | Tool available to the model | Where changes go |
| --- | --- | --- |
| Off | No shell | Existing read tools and any independently granted tools keep their own rules |
| Sandbox | `sandbox` runs `/bin/sh` in a disposable Debian container | Only the temporary copy, discarded after each command |
| Full host | `powershell` on Windows or `shell` using `/bin/sh` on macOS and Linux | The actual machine, starting in the workspace |

**Full host grants the worker account’s access.** One script can run multiple programs, reach the network, and read or change files outside the workspace, including credentials and security settings owned by that account. Output enters chat history and is sent to the chosen model. Keep command access off for untrusted models or accounts. Approvals control when a script starts. They cannot undo its effects or protect same-account state from that script.

In Nexus, enable the command feature in **Model providers** and choose the execution and approval settings for the folder in **Workspaces**. Owner access follows those settings automatically. Teammates also need a grant under **Access**. A chat with **No workspace** can never run commands.

For a standalone gateway, follow these steps.

1. In **Model providers** on the gateway, create a profile with the appropriate command feature. For an existing profile use `"outbound":"workspace"` and add `"host"` or `"sandbox"` to `features` in `profiles.json`. Restart after file changes and open a new chat. The model must support tool calls.
2. In worker setup choose **Agent commands** and **Command approvals**. Save permissions. When editing `worker.json` directly, set `execution` to `disabled`, `sandbox` or `host` and `approval` to `ask`, `task` or `unattended`. Changing worker policy disconnects the worker and cancels active work.
3. In gateway **Account access** select the account, segment, worker and model. Choose the same command mode and the approval level, then save. Select **Off** there to revoke commands for this combination. Other grants, including history and output access, remain unchanged.

For configured command approvals, the stricter setting wins. **Ask every time** shows the script before each command. **Ask once per task** shows the first script and authorizes further commands in that user request only. The next message needs a new approval, even in the same chat. **Unattended** persists across restarts and requires both sides to opt in. All three keep the per-call approval record and worker receipt. The policy field records automatic decisions with an `-automatic` suffix. These command settings apply to Unrestricted and to custom rules that follow configured policy.

[Chat approval profiles](chat.md#approval-profiles) can require more review or record a decision automatically. In Nexus account chats, only explicitly verified Turbo can approve actions automatically, for 15 minutes per chat and connection. Independently paired clients also support custom auto-approval rules. Automatic approvals can cover edits, tests, web requests and commands set to **Ask every time**. Disable any tools that must stay unavailable. A worker requiring independent consent refuses no-prompt actions that require that consent. Interactive terminal access uses its own consent flow.

For command-line administration, this example adds reviewed host commands to an existing account and then removes the grant. Replace `ask-host:chat` with `task-sandbox:chat` for sandbox commands approved once per task. Use `unattended` as the first component only for trusted automation. The suffix is the profile selector. A new command grant replaces the previous one for that account, segment, worker and selector.

```sh
symbioted shared grant "$G" ari lab alpha model-chat,output,approve,ask-host:chat
symbioted shared revoke "$G" ari lab alpha ask-host:chat
```

Each call starts a fresh non-interactive shell. Use at most 4,096 UTF-8 bytes of script, with LF line endings. The action has up to 60 seconds of active time. Waiting for a chat approval pauses this timer. [Approval timeout](chat.md#approval-profiles) defaults to five minutes and can be set to **No limit**. Combined output is capped at 64 KiB with a short preview and paged retrieval. Cancel from chat, revoke the grant or create `execution.stop` in the worker state directory to interrupt commands. Remove the file to permit commands again. A full host program can outlive its shell by starting independent work, and cancellation cannot roll back completed writes.

### Docker sandbox

Install a local Docker engine running Linux containers. Run `docker pull debian:bookworm-slim` on that machine once and keep the image current. The worker uses the standard Docker Desktop executable and local named pipe on Windows or `/usr/bin/docker` or `/usr/local/bin/docker` with `/var/run/docker.sock` on Unix. It never pulls automatically, uses a remote context or falls back to host execution. On Windows the sandbox runs Linux shell scripts. Native host PowerShell needs neither Docker nor WSL.

The worker streams a filtered workspace copy to `/work` over stdin. A change in the snapshot invalidates the review. Hidden files, protected names and links are omitted. Keep secrets out of the workspace. Limits are 16 MiB of source, 4,096 directory entries and depth below 24. The guest runs as UID 65534 with no external network, host mounts or Docker socket. It has a read-only image, temporary storage, one CPU, 256 MiB of memory and a 64-process limit. For a local integration test run `cargo test --locked -p symbioted --lib disposable_container -- --ignored`.

### Named test runners

On an upgraded worker with a local Docker engine, an owner can register up to eight fixed test commands in `worker.json`. Enable `test` on the worker and profile and grant the user `test`, `approve` and `output`. This is independent of permission to run arbitrary commands. Merge these fields into the worker policy.

```json
{
  "test": true,
  "test_runners": {
    "ci": {
      "image": "sha256:REPLACE_WITH_64_LOWERCASE_HEX_DIGITS",
      "script": "npm test"
    }
  }
}
```

Use the local image ID from `docker image inspect --format '{{.Id}}' IMAGE`. The Linux image needs `/usr/bin/timeout`, `/bin/sh`, `tar` and the project toolchain with dependencies ready offline. The [sandbox limits](#docker-sandbox) apply. Do not include secrets in scripts, images or project files. Restart the worker after editing the policy.

The model sees runner names and can request `test` with `{"argv":["ci"]}`. Each approval shows the fixed image and script. Changed inputs invalidate the review. The worker never interpolates model arguments into the script. Use `execution.stop` to halt a runner.

### Reviewed line edits

Use `read` with a one-based `start` and a `count` of 1–32. Check the returned range, the truncation flag and `next_start` before requesting another page. Use the revision from that read for every change to the file in one `edit_lines` call. The worker rejects the whole change if the revision has changed or any range is invalid or overlaps another range. After a stale review, read the affected regions again.

For example, the following edit inserts one line before the original line 4, replaces lines 9–10 and deletes line 20. Substitute the revision returned by the worker.

```json
{
  "path": "notes.txt",
  "revision": "<revision from read>",
  "edits": [
    { "start": 4, "count": 0, "lines": ["Background"] },
    { "start": 9, "count": 2, "lines": ["Updated summary"] },
    { "start": 20, "count": 1, "lines": [] }
  ]
}
```

Use up to 32 regions in a single request. Each string supplies one line without its line ending. Existing line endings are retained. The worker applies the same file protections as `patch`. Enable both `read` and `patch` and grant the user `approve` and `output`. Open **Agent activity** and expand a file entry to inspect the numbered excerpt or reviewed diff. A reviewed change can still fail at execution time. Check the final outcome before repeating an edit.

### Search and file creation

Enable `grep` alongside `read`, or `create` alongside `patch`, in the model profile. These features are opt-in. For a separately paired worker also set `"grep": true` or `"create": true` in `worker.json` after upgrading both sides. Creating a file requires a Unix worker, patch permission and approval for that file. Managed local workers use the provider settings and existing workspace grants.

## Enroll a provider

**Locally rehearsed only.** Pairing across machines remains pending. The provider initiates a mutual TLS WebSocket to the existing `workers_port`. The basic setup exchanges account IDs and heartbeats. [Publishing profiles](#publish-profiles-and-pin-sessions) is optional. Only published profiles can serve inference. This connection carries no worker commands. The [standard-stream provider](../README.md#run-a-separate-provider) still works independently.

On Linux or macOS, build with `cargo build --locked --release -p symbioted --no-default-features --features remote-provider`. Use that binary on provider B. Use a gateway build from the same revision on agent host A. Both sides must support the profile limits in the enrollment message. Each connection pins one agent host. [Additional hosts](#share-a-profile-across-agent-hosts) can share a provider state root. Keep this state separate from workers, workspaces and gateway state, even on the same machine.

1. On B, create a fresh provider key and certificate. Keep the key on B.

   ```sh
   umask 077
   P="$HOME/.symbiote-provider"
   symbioted shared provider-identity "$P"
   ```

2. Transfer B's `identity.pem` to A as `gpu.pem` and A's `identity.pem` to B as `$P/gateway.pem`. Verify both printed SHA-256 fingerprints independently. Use A's mutual TLS identity here. Its browser certificate serves a different port.
3. On A, choose a registered account. The first command prints its UUID. The second prints a confidential invitation valid for ten minutes. The last command allows A to offer that UUID to this provider.

   ```sh
   symbioted shared account-id "$G" ari
   symbioted shared enroll-provider "$G" gpu gpu.pem PROVIDER_FINGERPRINT
   symbioted shared grant-provider "$G" gpu ari
   ```

4. Deliver the invitation privately and save it alone in `$P/invite`. On B, put the following in `$P/provider.json`. Replace the address, gateway fingerprint and account UUID. Use mode 0600 for both files.

   ```json
   {
     "enabled": true,
     "provider": "gpu",
     "gateway": "100.64.0.42:9443",
     "grants": [
       {"issuer": "GATEWAY_FINGERPRINT", "account": "ACCOUNT_UUID"}
     ]
   }
   ```

5. On B, run `symbioted shared connect-provider "$P"` in the foreground. A checks the provider name, certificate and invitation. B accepts only the accounts approved on both sides. At least one must match. A rechecks the grants and consumes the invitation in one transaction. B removes the file after acknowledgment and prints `Provider connected.` on standard error. Restart the command to reconnect without an invitation.

**Trust and scope.** B trusts the pinned agent host to identify its registered accounts and authenticate its users. Enrollment establishes which account IDs the host may assert. It provides no independent proof of a user's presence or permission for a model request. A compromised host could assert any of its approved IDs. B derives the issuer from the verified host certificate. An identical UUID from another host has no authority. Account recovery changes the UUID and removes A's provider grants for that account. Repeat the account lookup and authorization on both sides after recovery. Worker permissions, including `model-NAME`, confer no provider access.

**Disable, revoke or rotate.** Both ends check their local policies every 250 ms, even when idle. Grant changes, a silent peer, unreadable policy or any change to `provider.json` end the connection. The command exits and requires an explicit restart. During inference both sides retain the two-second liveness check and the request keeps its own deadline.

- To disable B locally, atomically replace `provider.json` with `enabled` set to `false`. Remove an individual grant there to revoke just that host and account.
- On A, use `symbioted shared revoke-provider "$G" gpu ari` to remove one grant or `symbioted shared unpair-provider "$G" gpu` to remove the provider identity and all its grants. A same-named worker stays enrolled.
- To rotate B, create a fresh provider identity in a new directory, verify its fingerprint and run `symbioted shared rotate-provider "$G" gpu NEW_CERT NEW_FINGERPRINT` on A. This preserves A's provider grants, replaces the binding and blocks the old key. Stop the affected provider process and install only the fresh provider identity files and invitation into its original link directory. Preserve the existing policy, verified gateway certificate and usage journal. If A changes keys, verify its new fingerprint before replacing the certificate and issuer grants on B.
- If enrollment fails, check the role, fingerprints, address, file permissions and matching UUIDs. For an expired invitation or lost acknowledgment, unpair and issue a fresh invitation and grants. Never copy a worker identity or put an invitation on the command line.

### Publish profiles and pin sessions

On B, save the [model definitions](../README.md#connect-a-model) in `$P/profiles.json` with mode 0600. Keep the endpoint path, private IP pin, trust anchor and secret files on B. To offer the example `chat` profile to Ari in `lab`, replace `$P/provider.json` with the following policy. Use the same verified issuer and account UUID as in enrollment.

```json
{
  "enabled": true,
  "provider": "gpu",
  "gateway": "100.64.0.42:9443",
  "profiles": {
    "chat": {"owner": "ACCOUNT_UUID", "billing_owner": "ari"}
  },
  "grants": [
    {
      "issuer": "GATEWAY_FINGERPRINT",
      "account": "ACCOUNT_UUID",
      "profiles": {"chat": ["lab"]}
    }
  ]
}
```

The top-level `profiles` map selects what B may publish. Each entry requires an owner UUID or an explicit `null` for a team profile. The public `billing_owner` label identifies who pays. Use 1–48 ASCII letters, digits, hyphens or underscores. Each grant lists the segments allowed for each profile. A personal profile stays restricted to its owner even if another grant lists it. Omitted maps publish nothing. The provider sends up to 32 profiles within the 64 KiB enrollment frame. Changes to the policy, published model file or configured CA file close the connection. Run `symbioted shared connect-provider "$P"` again after changes.

On A, keep the `grant-provider` authorization and add a separate model grant on the selected worker. A direct `model-chat` grant covers only A's own profile.

```sh
symbioted shared grant "$G" ari lab alpha member,discover,read,history,model-gpu/chat
```

From the [paired terminal](#give-each-client-a-scope), inspect the recipients before choosing a session.

```sh
symbiote shared --client "$C" --list
symbiote shared --client "$C" --worker alpha --provider gpu/chat --new
symbiote shared --client "$C" --session UUID
```

Each worker lists authorized selectors under `profiles` and public details under `models`. Check the provider device, destination class and origin, model ID, billing owner, features, context size and disclosure policy. For `gpu/chat`, a loopback origin means the model runs on `gpu`. For direct profiles the gateway is the provider. Shared direct profiles show `gateway` as billing owner and the offline mock shows `none`.

Without `--new`, the terminal opens the latest matching session or creates a fresh one. The gateway pins the provider enrollment and a destination revision alongside the existing owner, segment and workspace. Replacing the provider, changing the model or endpoint, switching the trusted CA or tailnet IP, or changing ownership, billing, features or disclosure requires a fresh session. Rotating a secret alone preserves the pin. Existing direct sessions retain their original destination and history on upgrade.

To use a personal subscription through the signed-in application on B, see [Ollama Cloud setup and reauthorization](hosts.md#use-a-personal-ollama-cloud-subscription). This provider-only option publishes a hosted, prompt-only model. Its policy requires one subscriber and issuing host.

### Run a turn through the provider

Open the pinned session in the paired terminal. Check the provider, endpoint origin and disclosure policy in the header, then type a prompt and press **Enter**. Press **Esc** to cancel. A keeps the session and records text as it arrives. B receives the prompt and context even if its model runs on loopback. Only B loads the model credential and contacts its configured endpoint. The proxy disables HTTP redirects, retries and system proxies.

- With `prompt_only`, B accepts instructions, conversation history and the current prompt. Both hosts reject tool definitions and results.
- With `workspace`, A selects tools from the profile and the actor’s grants. Both hosts use the same built-in schemas. B returns a tool request only after the full stream passes validation. A checks it again and coordinates any required review. Worker C has the final veto over workspace actions. A can include the resulting preview in the next model call.
- For a reviewed edit, enable `patch` in the workspace profile and worker policy. Grant the actor `patch,approve,output` on A in addition to the model and session grants above. Review the exact replacement before approving.

A tries to compact history if the input exceeds the model budget or 64 KiB frame. It gives the reply the remaining context up to any configured run budget. B enforces its local limits and the request deadline. Keep the host clocks synchronized. One connection handles one inference call at a time with up to four queued. B waits for acknowledgments after eight outstanding text chunks. Cancelling a run closes the active model request. A partial reply can remain in history, and the endpoint may have already charged for the request.

Discovery, selection and reconnects make zero inference calls. If the provider goes offline or access changes, authorized history remains available by ID with the destination hidden. A shared chat never grants model access. To use another provider or a direct profile, open another session explicitly.

### Send a PNG and reuse context

For paired providers, add `"replay"` to a workspace profile’s features on the inference host to preserve vendor tool IDs, preambles and private continuation fields for follow-up calls. Upgrade both ends first. Native Messages workspace profiles require this feature when paired. Direct inference uses in-memory replay automatically. File-based Chat Completions profiles need `"replay"` to accept text before a tool call. Fleet peers negotiate support at discovery.

Use matching customer builds on the terminal, A and B. Both features are optional. On B, set `outbound` to `workspace` in an enrolled Chat Completions profile. Add `"compact"` to its `features` to enable context compression and reuse. Add `"images"` only when the selected endpoint supports inline PNG data URLs and is approved to receive the image on **every model call in the turn**. For example, `["read","usage","images","compact"]` also enables reads and usage reporting. Reconnect B and open a fresh session after changing features. Older peers can reject the new feature names. Remove both features and reconnect for the original text protocol.

On A, grant image submission separately from provider and model access. This permission applies to the actor, segment and worker. The CLI still requires the exact destination choice for each upload.

```sh
symbioted shared grant "$G" ari lab alpha image
```

On the paired terminal, run `symbiote shared --client "$C" --list`. Verify the model, origin, disclosure policy and billing owner. Set `CHOICE` to the matching value under `providers[].choices["gpu/chat"]`, and `SESSION` to a session already pinned to that profile. Review the entire image before sending, including any transparent regions. Supply the prompt on standard input.

```sh
printf '%s' 'Summarize the highlighted rows.' |
  symbiote image --client "$C" --session "$SESSION" --choice "$CHOICE" --png ./sample.png
symbiote shared --client "$C" --session "$SESSION"
```

The first command submits once. Use the second to follow the run and review actions. A submission timeout or partial reply can leave the outcome uncertain. Check the session and provider ledger before considering any new submission. Never resubmit automatically. Revoke with `symbioted shared revoke "$G" ari lab alpha image`. Existing model, segment and enrollment checks remain in force.

- The [terminal](../symbiote/src/shared.rs) accepts one non-interlaced 8-bit RGB or RGBA PNG up to 2 MiB, 4,096 pixels on either axis and 4,194,304 pixels total. It tries lossless compression and strips supported metadata, including color profiles. Pixel samples are preserved, although color rendering can change. Other formats, animation, unsupported chunks and oversized files fail closed. The [browser composer](chat.md#run-a-session) can prepare a PNG for this route. Subscription profiles do not support image uploads.
- The [gateway](../symbioted/src/shared/api.rs) admits four concurrent uploads, with a 15-second body timeout. Only paired bearer clients can submit. The gateway keeps image bytes in memory for the turn. History includes the prompt, generated text and tool events. Reopening the chat does not recreate the attachment. B sends the entire vendor request on every call, including the base64 image. The full serialized body counts toward the existing context, run and quota estimates. Budget for each follow-up call. The endpoint may retain data under its own policy.
- The [provider transport](../symbioted/src/shared/provider/transfer.rs) keeps the original 64 KiB limit for a complete inference envelope and transfers PNG data separately in 32 KiB binary fragments. Both endpoints validate the image. Staging has a two-second limit, so large files on slow links may interrupt the provider connection. Supervise a new connection with the original pins. Route changes are explicit and apply to new work.
- With `compact`, text-only envelopes of 1 KiB or less still use the original single-message path. For larger requests and images, B keeps one previous request and at most one image in memory per pinned link for up to 60 seconds. A session, account, segment, profile or destination mismatch gives a cold transfer. A fresh link starts empty. B acknowledges the available version and matching image before A sends data. A sends the changed suffix of the serialized context only for a matching version, and tries zlib compression when useful. A missing version or image gets a full replacement before dispatch. B checks the reconstructed bytes, authorization, deadline and quota before inference. Reuse never runs a tool or contacts the model by itself.

### Set quotas on B

Configure a private `quota` inside each entry in `$P/provider.json` under `profiles`. For example, this team profile admits up to 40 calls and reserves up to 100,000 tokens per UTC day across all approved hosts and accounts.

```json
{
  "owner": null,
  "billing_owner": "lab",
  "max_concurrent_requests": 2,
  "quota": {"daily_calls": 40, "daily_tokens": 100000}
}
```

Omitted daily allowances default to **100 calls and 1,000,000 tokens**. The call ceiling can be 0–10,000. A zero daily allowance stops inference. For enrolled profiles, the publisher's `max_concurrent_requests` takes precedence over the corresponding model definition. If neither sets a value, an existing `quota.concurrent` retains its value. Otherwise the default is 0. A reviewed edit typically consumes two calls, one for the proposal and one for the response after the worker acts. A refusal on that second call leaves a completed edit in place. Daily proxy quotas cover the enrolled proxy only. The separate standard-stream command is for trusted local use.

B checks the issuer, account, segment, publication and pinned destination for each call. It validates the request and reserves the estimated input plus the requested reply. If the remaining daily allowance is smaller, B reduces the reply allowance to fit and rejects the call if no output token fits. On success it charges the larger of the estimate and reported count for each side. Estimates use one token per four serialized bytes, rounded up. A vendor can report more than the reservation. B charges the overage against subsequent admissions. Actual vendor charges can therefore exceed this estimate.

Keep `$P/usage` on a private local filesystem with file locking. Each profile has a journal per UTC day numbered from the Unix epoch. A `reserved` record without a matching `settled` record, or a settlement with `uncertain: true`, retains at least the full reservation. A crash releases the concurrent slot. Request markers in `usage/.seen` block duplicates from that issuer across restarts and day boundaries. The journal contains opaque request digests and numeric accounting data. It omits prompts, responses and credentials.

Keep the usage directory through upgrades and provider identity rotation. Monitor disk usage, including one small marker per admitted call. Stop all connections before backing up B. A gateway snapshot does not include B's ledger or credentials. If the journal is corrupt or unwritable, correct storage or restore a known current copy before enabling inference. Deleting accounting files or restoring an older copy loses usage and replay protection.

### Share a profile across agent hosts

Use one provider state root and one process per pinned host. Add a top-level `"hosts": {"west": "100.64.0.43:9443"}` to the existing policy. The primary host still uses `gateway`. Add the second host's issuer, its account UUID and its exact profile and segment grants to `grants`. With multiple hosts or issuers, a personal publication also needs `"owner_issuer": "GATEWAY_FINGERPRINT"` alongside its owner UUID. B hides an ambiguous personal profile. A team publication requires an explicit null owner.

1. Generate a separate link identity with `symbioted shared provider-identity "$P/hosts/west"`. Repeat [enrollment](#enroll-a-provider) on the second gateway with that public certificate and the same provider name. Put its verified `gateway.pem` and single-use `invite` under `$P/hosts/west`.
2. Keep the shared `provider.json`, `profiles.json` and `usage` in `$P`. Run `symbioted shared connect-provider "$P"` and `symbioted shared connect-provider "$P" west` separately. Restart each affected process after changing the shared policy.
3. Check discovery from each account. Only deliberate team grants should expose the same profile on both hosts. Limits apply by profile name within this state root. A second root or alias creates separate accounting.

### Troubleshoot and roll back

| Terminal message | What to check |
| --- | --- |
| Provider unavailable | Check B's foreground process, private route, both pins, protected files and ledger permissions. Reconnect the original link explicitly. |
| Provider access revoked or profile changed | Check account recovery, provider and worker grants on A and the issuer, owner and segment on B. Select a fresh session if the pinned destination changed. |
| Provider quota exhausted or busy | Check the UTC allowance and active calls on B. No extra call was sent for a refused request. |
| Inference interrupted or duplicate blocked | Compare B's journal with the endpoint's counts before deciding whether to submit anything else. A partial reply is not a completed tool request. |

To disable the proxy, set `enabled` to false in an atomic replacement of B's private policy, then stop any service configured to restart it. For permanent removal, run `symbioted shared unpair-provider "$G" gpu` on each gateway. Leave C's journal intact. Inspect `symbioted shared outcomes "$G"` for work that may already have started. A disconnected review expires and a reconnect cannot authorize that proposal.

Reopen the old chat by ID with `symbiote shared --client "$C" --session UUID`. History remains subject to its original account, sharing, segment, worker and output permissions. For a fresh direct chat, use an independently configured profile already granted on A, for example `symbiote shared --client "$C" --worker alpha --provider mock --new`. Confirm the destination before sending a prompt. Do not transfer B's key, migrate a live turn or automatically retry an uncertain charge. There is no fallback from local to hosted inference.

## Give each client a scope

Run the following on the gateway to share read-only access to `alpha` in `lab`. The owner can share individual chats. Sam's access to those chats still needs a separate invitation from their owner.

```sh
symbioted shared grant "$G" ari lab alpha member,discover,read,history,model-mock,inspect-system,manage
symbioted shared grant "$G" sam lab alpha member,discover,read,history,model-mock
```

| Permission | What it allows |
| --- | --- |
| `member`, `discover` | Both are required to see or use this worker in this segment. |
| `inspect-system`, `inspect-gpus`, `inspect-software`, `inspect-network`, `inspect-tasks` | Each requires the matching worker setting. A multi-section query fails as a whole on any denial. |
| `worker-context` | Allow eligible enrolled or fleet providers to receive [worker details](#worker-details-in-the-system-prompt) with matching inspection grants. |
| `read`, `history` | Both are required to open a chat and see its source data. |
| `model-NAME` | Use the named direct profile if its owner and quota allow it. |
| `model-DEVICE/NAME` | Discover, pin and use an enrolled provider's profile when both hosts authorize the account and B allows this segment. |
| `image` | [Submit a PNG](#send-a-png-and-reuse-context) to an authorized image-capable enrolled provider. |
| `output` | Read tool artifacts and sessions containing reviewed-action outputs. |
| `patch`, `test` | Request the specific action where the model profile and worker both support it. Tests also require the [Linux sandbox](../README.md#review-an-action). |
| `approve` | Review and decide once on your own actions from a paired client or signed-in browser in the same segment. Requires the corresponding tool and output grants. |
| `web_search`, `fetch_page`, `browser` | Approve each external disclosure separately. Requires an enabled workspace profile, gateway settings, `output` and `approve`. |
| `transfer` | Preview and approve one create-only transfer. Both endpoints need `read`, `approve`, `transfer` and opted-in workers. |
| `desktop` | Request one local consent prompt for a capture or click. Requires `read` and an opted-in Mac worker. |
| `terminal` | Start a [time-limited interactive shell](optional-features.md#interactive-linux-terminal) with `read`, worker opt-in and separate consent at both ends. |
| `phone-file` | Offer or read one [selected text file](optional-features.md#offer-one-text-file) on a paired phone worker in the same account and segment. |
| `manage` | Set viewer or contributor access on sessions you own. Account and segment administration stays local. |

For example, to let Ari request Linux tests through a configured `dev` profile, enable `test` on that worker and grant `model-dev,test,output,approve` in addition to the read grants. Use `symbioted shared revoke "$G" ari lab alpha test` to withdraw the tool. The worker retains the final veto.

On a client, choose a private path for a new credential. Use a distinct file for each device and segment.

```sh
umask 077
C="$HOME/.symbiote-lab.json"
symbiote pair --origin https://gateway.example.test:8443 --ip 100.64.0.42 \
  --segment lab --label laptop --client "$C"
symbiote shared --client "$C" --list
symbiote shared --client "$C" --worker alpha --provider mock --new
```

Open the printed URL in a browser supporting [passkeys and WebAuthn JSON methods](https://developer.mozilla.org/en-US/docs/Web/API/PublicKeyCredential/parseCreationOptionsFromJSON_static). Enter the account and invitation for registration or recovery. Leave the invitation blank for subsequent sign-in. Check the client label, code and segment before confirming. Codes are valid for two minutes and require the requesting terminal's secret. Browser sessions last one hour, terminal credentials 30 days. For a private HTTPS issuer, configure browser trust and supply `--ca ISSUER.pem` when pairing the terminal.

Use Tab to inspect a section, Ctrl+Y to approve once, N to deny, Esc to cancel and Ctrl+Q to detach. Reopen a chat with `symbiote shared --client "$C" --session UUID`. To give Sam access, run `symbiote share --client "$C" --session UUID --actor sam --role view` and tell Sam the session ID. Use `contribute` to allow new turns or `remove` to withdraw access. The contributor uses their own permissions. All events, extracted checkpoints and artifacts inherit the session's source requirements. Loss of a required grant blocks the whole history.

List client IDs with `symbioted shared clients "$G"`. Use `symbioted shared revoke-client "$G" CLIENT_UUID` to revoke one client or `symbioted shared recover "$G" ari` to invalidate that account's existing passkey, invitations and clients and issue a new registration invitation.

## Choose among paired agent hosts

Use [the host directory](hosts.md#select-a-host-and-model) to register each client file under a local name. `symbiote hosts --store DIR list` shows authorized devices and models. `symbiote hosts --store DIR prefer NAME --provider DEVICE/PROFILE` sets a default. Use `symbiote shared --store DIR --host NAME --worker WORKER --new` for a one-time selection. Reopen with `symbiote shared --store DIR --session UUID` even after changing the default. The existing `--client` commands still work.

## Review a run in the browser

Open the gateway's trusted HTTPS origin and sign in with a passkey. To review a terminal run, use the initiating account. To install, use the browser's install or home-screen action on Android, or Share → Add to Home Screen in Safari on iOS. Open the installed app and sign in there if prompted. Verify that locking the phone and reopening the app preserves the session on your device.

Choose a segment in the account menu. Start a **New session** with an authorized worker and gateway provider or open an existing session. Use **Refresh sessions** to pick up new terminal sessions. The live view shows the most recent 200 activity entries. The full durable stream remains on the gateway. Open **Session details → Inspect worker** to sample a granted section while the panel is visible. The panel clears on disconnection, loss of permission or when hidden.

Before choosing **Approve once** or **Deny**, verify the account, worker, workspace, model destination and command or diff. Expand **Exact arguments and revisions** for the full typed request, policy, revision and call ID. The browser fetches the current worker review on resume and again before deciding. If the request changed, inspect the latest state and start a fresh turn as needed. **Cancel run** requests cancellation. A worker that requires independent confirmation still needs its local decision.

The service worker caches only the public shell, icons, manifest, JavaScript, CSS and WebAssembly. Assistant text supports Markdown and math. Raw HTML, tool output, inspection reports and approvals are rendered as text. Offline and hidden views disable action controls. No command is queued for reconnect. Sign out to revoke the browser cookie. Terminal pairings remain independent.

For native apps, follow the [phone installation and pairing guide](optional-features.md#native-clients). Use a separate pairing for each installation. The [prompt revision commands](optional-features.md#personal-prompt-revisions) manage your personal instructions from a paired terminal.

## Disconnects and recovery

Idle workers and providers probe the gateway after 60 quiet seconds on direct connections and 240 seconds by default on relayed connections. An authenticated message restarts the timer. An unanswered probe closes the connection after five more seconds. A silent peer can appear online during this window. Work can start immediately on an established connection. [Relayed links](relay.md#configure-idle-presence) can override the idle interval.

Closing a client does not cancel its turn. Closing the gateway interrupts remote work and invalidates pending approvals. During execution the gateway rechecks authorization and sends a renewal for the current job every 250 ms. Only that renewal can extend the two-second worker lease. Presence traffic and terminal input have no such authority. The watchdog reserves one interval for cleanup. After a restart, a worker reports the recorded outcome for each outstanding call ID. No dispatch is automatically retried.

Check `symbioted shared outcomes "$G"` for the 100 most recent calls. An accepted call without a durable result remains `unknown`. Inspect the worker before asking for another action. Cancellation cannot undo a completed effect. Keep the worker's `journal` directory across restarts and key rotation. Monitor disk use for the worker journal and gateway. The [offline maintenance tool](operations.md#retention-and-recovery) can prune old shared sessions.

For local work during an outage, explicitly start `symbiote local --workspace ./demo --provider mock --new`. Standalone history and credentials are separate.

## Client API

Terminals use their paired bearer credential over HTTPS. Browsers use the one-hour secure, HTTP-only, same-site cookie issued by passkey sign-in. A same-origin `POST /auth` with `{"op":"session"}` returns the account, available segments and a session-bound CSRF token. Send it as `X-Symbiote-CSRF` on browser API calls, pairing review and confirmation, and sign-out. Set `X-Symbiote-Segment` on browser `/v1` requests and `X-Symbiote-Revision` from the current review on decisions. Cookie-authenticated POSTs require the configured origin. Never log credentials or CSRF tokens. Administrative operations have no remote route.

| Endpoint | Contract |
| --- | --- |
| `GET /v1/discover` | Actor, segment, `agent_host` with origin and opaque account-scoped ID, `providers` with direct or enrolled status and opaque selector choices, and `workers` with availability, models, inspection grants and tools. Each folder entry includes its immutable `workspace_id`, display label, linked machine name, enabled state and available models. The first page can also include a separate `chat_only` target for the managed owner. Use its returned identifiers to start a chat without a folder. When `provider_settings.machine_wide` is true, omit `workers` when saving a provider. When `next` is present, request `?after=` with its URL-encoded value until it is absent. Provider presence does not test the model endpoint or vendor sign-in. |
| `GET /v1/sessions` | Up to 256 recent owned or shared sessions in this segment, filtered through the same source checks as replay. Linked children include `parent_session` and remote children include `agent_machine`. Browser responses include authorized previews, access flags and personal organization. |
| `POST /v1/organize` | Browser only. Create, rename or remove a personal collection, or edit a session’s title, pin, archive and collection. Grouping requires the same account, segment, worker and root. |
| `GET /v1/pending?session=UUID` | Fresh approval frame for the initiating account only, after comparing the worker's current review to the original. |
| `GET /v1/sync?session=UUID&after=N` | Up to 64 ordered event frames, followed by a ready frame when caught up. A pending call ID prompts a fresh review. |
| `POST /v1/prompt` | Session and owner action for [personal prompt revisions](optional-features.md#personal-prompt-revisions). The owner always comes from the current client. |
| `POST /v1/phone` | Paired foreground file enrollment, lease polling, single completion, disablement or one read by a second client. |
| `POST /v1/terminal` | Paired shell preview, explicit consent, ordered exchanges and stop. Terminal IDs are independent of agent approvals. |
| `POST /v1/image` | Paired bearer client or signed-in browser with CSRF and segment headers. Use `application/octet-stream` with `X-Symbiote-Destination` set to the discovered choice. Send one bounded newline-terminated versioned `submit` frame immediately followed by one metadata-free PNG. Existing submit ID deduplication applies. |
| `POST /v1/command` | One newline-terminated [versioned frame](../symbioted/src/protocol.rs) containing a [command](../symbioted/src/protocol/chat.rs). Open with `?worker=alpha&profile=mock` or `?worker=alpha&profile=gpu%2Fchat` for new or latest selection. Browsers also send the discovered `workspace_id` for new and latest selection. Omit the workspace and profile on ID opens. An optional `agent` on open must match the current host and account scope. A saved model preference sends its `choice` alongside `agent`, worker and profile for new or latest selection. The server compares these values after authentication and still checks all grants. Subsequent commands take no target parameters. |
| `GET /v1/events?session=UUID&after=N` | SSE carries versioned replies. Read `X-Symbiote-Target` on every connection and hide prompt entry when `X-Symbiote-History-Only` is `1`. Only durable events advance the sequence. Resume via `after` or `Last-Event-ID`. Streams rotate after 60 seconds. Add `&export=true` to stop at the end of saved history. |
| `GET /v1/artifact?session=UUID&sequence=N` | Authorized bounded tool result for one event. |
| `POST /v1/device` | [Typed paired-terminal requests](../symbioted/src/protocol/device.rs) for a transfer preview, decision, attended request or attendance renewal. No browser access. |
| `POST /v1/share` | JSON fields `session`, `actor` and `role` with the same choices as the CLI. |

Commands, worker frames and provider frames are limited to 64 KiB. Each listener admits at most 64 concurrent connections. The gateway admits up to 32 ordinary turns and serializes turns per session. A delegated continuation can run on its parent's thread or in a bounded pool without taking another ordinary turn slot. Each worker runs one job with up to four waiting requests. A browser can resume a disconnected event stream from SQLite. A lost remote execution stream interrupts the child and never resubmits its work. Raw inspection reports stay local. An authorized inspection tool can return a redacted summary to the model and record it in the owner's conversation.

## Verify

On Linux with Docker and nested user namespaces available, run the isolated rehearsal from the repository root.

```sh
rustup target add wasm32-unknown-unknown
npm --prefix web ci
npm --prefix web run build
cargo build --locked --workspace --features symbioted/remote-provider
SYMBIOTE_TEST_PROVIDER=1 scripts/check-shared.sh
scripts/check-web.sh
scripts/check-phase7.sh
scripts/check-phase9.sh
```

The [harness](../scripts/check-shared.py) uses fresh software passkeys, synthetic files, two accounts, two workers, two segments, a loopback model and a real pseudo-terminal. A disposable network namespace supplies the test address. Gateway and worker processes run under separate unprivileged accounts. The script freezes the gateway during a write and a test, checks the journal, restarts and checks for duplicates.

With `SYMBIOTE_TEST_PROVIDER=1`, the [provider checks](../scripts/check_phase7.py) also run under a third service account. They verify identity and account restrictions, invitation replay rejection, local disablement, key rotation and live revocation. Two providers and a direct profile share a name. Discovery, terminal selection, replay, reconnect and destination changes must generate zero calls. Separate loopback and recording HTTPS fixtures check live text, usage, deadlines, cancellation, disclosure and one approved edit with fragmented arguments. Interrupted, malformed, mixed and unauthorized tool calls must never reach the worker. Omit the variable for a default build.

The [split rehearsal](../scripts/check-phase7.sh) builds separate role binaries. It adds gateway loss after a worker write to the [quota and interruption cases](../scripts/phase7_rehearsal.py). It also runs the [host selection checks](hosts.md#check-the-configuration). See [provider testing](provider-testing.md) for the optional local model and physical rehearsal.

The [browser rehearsal](windows-and-wsl.md#browser-checks) adds a real passkey ceremony with a virtual authenticator, a temporary Chromium install, a second WebKit client, an isolated test and audit assertions.

For a single-machine tailnet check with Python `cryptography` and `cbor2` installed, run `python3 scripts/check-shared.py target/debug/symbioted "$(tailscale ip -4)"`. This temporarily opens two authenticated listeners on that address. It skips the separate-account consent case and omits Linux commands on unsupported hosts. This does not verify routing between physical hosts, the deployed tailnet policy or a hardware authenticator.
