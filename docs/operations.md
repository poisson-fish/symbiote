# Deployment, tools and recovery

These packages are for evaluation. Test installation, service startup and backup recovery with disposable state on your target platform.

## Capability matrix

| Target | Package contents | Available when configured and permitted | Runtime evidence |
| --- | --- | --- | --- |
| Linux x86-64 and ARM64 GNU | Unified agent (`symbioted`), terminal (`symbiote`), user service | Workspaces, reads, inspection, patches, Python tests with isolation, Docker/host commands, fleet-shared models, gateway web tools on Debian-layout hosts | Linux automation only. Verify service installation separately |
| Linux x86-64 and ARM64 musl | Static outbound worker (`symbiote-worker`) and user service | Same worker checks as GNU Linux | No Pi measurements or reboot check |
| Linux RISC-V 64 and ARMv7 hard float musl | Static outbound worker (`symbiote-worker`) and user service | Reads, inspection, patches, transfers. No test runner on these architectures | Cross-build only, hardware unverified |
| macOS Apple silicon and Intel | Unified agent (`symbioted`), terminal (`symbiote`), LaunchAgent, attended helper | Workspaces, reads, inspection, patches, Docker/host commands, fleet-shared models, gateway search and retrieval. Attended helper needs macOS 14+ | Unified agent and Nexus onboarding tested. Service installation unverified |
| Windows x86-64 | [Native unified agent](windows-and-wsl.md#host-a-native-gateway) (`symbioted.exe`), terminal (`symbiote.exe`), user logon tasks | Workspaces, chat, fleet-shared models, reads, granted inspection, optional host PowerShell and Docker sandbox, Windows ACL checks | Cross-build only, runtime unverified |
| WSL 2 | Linux package inside distro | Distro filesystem, interop and namespace checks apply | [Distro setup](windows-and-wsl.md#enroll-two-workers) unverified |

Optional tools default to off. A build or an advertised tool does not establish support on an untested machine. See [agent commands](gateway.md#agent-commands) for optional host or sandbox execution on shared workers. Use an ordinary account and keep state, executables, service definitions and secrets outside workspaces. Full host commands have access to all resources available to the worker account.

## Gateway web tools

For a Nexus-managed agent, open **Machine settings → Tools → Web services**. Save a Brave Search API key or enable public page retrieval. Nexus sends the key over the encrypted management session. The agent keeps it in a private file outside the workspaces. The dashboard can replace or remove the key and never receives it back. Replacement and removal affect all workers on that agent. A locally configured search provider or page setting takes precedence.

Select a workspace, check the desired web tools, then select **Save permissions**. This enables owner access for that workspace. Other users still need their own grants. In **Models & Web**, enable the same tools under **Public web** on a model profile and open a new session. The isolated browser requires the [local installation and startup checks](#browser-dependencies). Search and page retrieval work independently. No agent restart is needed for changes made in Nexus.

If the model is shared across the fleet, save the search key and set workspace permissions on the **chat host**. Edit **Public web** on the machine sharing the model. Only the chat host needs a search key for that chat.

If search is missing, check **Session details → Web search** for the selected model and workspace. **Live tools** combines all available models. The file tool `search` only searches a file. **No workspace** and **Read Only** both exclude `web_search`. Choose the configured workspace and **Restricted** to review each query. A provider limit of one model call per run also prevents tool use.

### File configuration

Enable each tool independently. Merge the following `web` entry into the private [gateway configuration](gateway.md#start-the-gateway). Omit unused settings. The search key is an owner-only regular file containing the token.

```json
{
  "web": {
    "search": {"name":"brave","secret_file":"/srv/symbiote/private/search.key"},
    "pages": true,
    "browser": false
  }
}
```

Add the desired feature names to the named model profile in `profiles.json` with `"outbound":"workspace"`. For browser-managed profiles, restart the configured gateway and select **Search the web** or **Fetch public pages** under **Public web** in the provider editor. Grant only those same actions to the account for its selected worker. For example, the following adds search and page retrieval to existing read, history and model grants.

```sh
symbioted shared grant "$G" ari lab alpha approve,output,web_search,fetch_page
```

Restart the gateway after changing its config. A profile feature change starts a new scope, so open a new session. The mock, standalone, subscription and prompt-only profiles cannot offer these tools. Every request needs a one-use decision. The gateway rechecks grants, expiry and the proposal on browser resume. Use Restricted to inspect the exact query, URL and any form data. [Turbo and custom profiles](chat.md#approval-profiles) can automatically approve web requests. External requests cannot be recalled. A lost reply leaves the outcome uncertain. Do not repeat a submission without checking the destination.

* `web_search` uses the [Brave Web Search POST contract](https://api-dashboard.search.brave.com/api-reference/web/search/post). It sends `q` (limited to 384 UTF-8 bytes and 75 words), `count: 8` and `result_filter: ["web"]`. The gateway supplies the subscription header. An operator can set `search.endpoint` to a compatible HTTPS service with a dedicated key. The review shows the name and destination. Search never follows redirects. Up to five results include a title, HTTPS URL and excerpt. Definite HTTP errors return a bounded, credential-free error result (including mapped Brave `error.code` categories when present) without locking the session read-only.
* `fetch_page` requests UTF-8 HTML, XHTML, Markdown or plain text, in that preference order. It negotiates HTTP/2 or HTTP/1.1 and accepts gzip or identity encoding. The gateway extracts readable text from HTML, stripping scripts, styles, navigation, hidden text, images and inline link URLs. Each of up to three redirects requires a fresh destination check. Redirect loops stop before revisiting a URL.
* `browser` inspects static HTML or fills up to eight named text fields in a single form. For a local preview use `submit: false`. A separate reviewed request with `submit: true` allows an explicit POST of only the displayed fields back to the same URL. No hidden form fields, redirects, links, scripts or page-supplied navigation are sent. Never enter credentials. A POST can change external state.

All three tools identify themselves as `Symbiote/0.1 (+https://symbiote.nexus)`. They require a DNS hostname, HTTPS on port 443, public DNS answers and a connection pinned to one approved address. IP literals, mixed public and private answers, loopback, tailnet, link-local, metadata and reserved ranges are refused. Proxies, cookies, automatic redirects and automatic retries are disabled. Only `fetch_page` accepts compressed responses.

The gateway limits both transferred and decoded bodies to 4 MiB, each HTTP request to eight seconds and the entire operation to 20 seconds or the remaining approval and run time, whichever is shorter. Results are tagged as untrusted, bounded to the existing 2 KiB JSON preview and charged against tool bytes and subsequent model input. The browser and terminal display results as text.

If a page result has `truncated: true`, calling `fetch_page` with the exact same URL in the same turn returns the next section locally. Each section counts toward tool and context limits. The gateway checks access again and keeps up to 16 partial pages totaling at most 4 MiB of extracted text in memory per turn. It drops completed pages and evicts the least recently used page first. Repeating a finished, failed or evicted URL or an identical search query during that turn sends no new request. A later turn requires a fresh approval for any new network request.

### Page retrieval failures

The gateway allows one `fetch_page` request per hostname at a time across chats, with a one-second gap after each request. Concurrent requests to a busy host return a busy result. Cooldowns are held in memory and checked before DNS on each hop. No retry is scheduled.

| Observation | Gateway behavior |
| --- | --- |
| HTTP 401 Unauthorized | The gateway sends no site credentials. Pause that URL for 60 seconds and look for a public copy. |
| HTTP 403 Forbidden | The server refused access. The status alone does not explain why. Pause the same URL for 60 seconds and leave other paths available. |
| Site verification required | An explicit [Cloudflare challenge header](https://developers.cloudflare.com/cloudflare-challenges/challenge-types/challenge-pages/detect-response/) is present. Discard the challenge, even on HTTP 200, and pause the host for 60 seconds. |
| HTTP 429 Rate limited | Pause the host for 60 seconds. |
| `Retry-After` on 401, 403, 429, 503 or a challenge | Use the supplied delay or HTTP date for the host, bounded to one second through 24 hours, in place of the default pause. |

Failed lookups return bounded observations for DNS, connection, timeout, HTTP and content errors. The gateway records the category independently of untrusted text. A failed request may still have reached the destination or used search quota. Cancellation or revoked access still stops the turn.

After an interruption, **No web result recorded** means the gateway has no usable receipt for a lookup. The chat remains available and the gateway does not replay the request. This also applies to older approved `fetch_page` and `web_search` calls. An older browser request may have submitted a form. If the gateway cannot rule that out, the session stays read-only.

For a blocked page, look for another public source or provide the text directly. A search snippet or a **Retrieved** label alone cannot verify a claim. Older **Retrieved** records can even include error responses.

### Browser dependencies

Use an unprivileged Linux gateway with user namespaces, Bubblewrap, util-linux, Chromium at `/usr/lib/chromium/chromium`, Debian system Python, system fonts and an operator-owned Playwright environment. For example, provision the environment as an administrator with

```sh
/usr/bin/python3 -m venv /opt/symbiote-browser
/opt/symbiote-browser/bin/pip install playwright==1.66.1
```

Set `web.browser` to true and grant the `browser` feature and permission separately. The gateway probes a fresh browser in a disposable mount, process and network namespace at startup. If isolation or launch fails the tool stays hidden. It uses a private temporary home, no personal browser data, no clipboard permissions and no downloads. Chromium has no host network. Only the gateway retrieves reviewed documents or submits approved data. Disable the flag and restart to remove this capability.

## Transfer a file

A paired terminal selects the source through an existing writable session and explicitly selects a different destination in the same segment. On both Unix workers set `"transfer":true` in `worker.json`. This operation stays hidden when `independent` is required. The current transfer has no worker-local consent UI. Keep that policy enabled on protected workers.

```sh
symbioted shared grant "$G" ari lab alpha member,discover,read,history,transfer,approve
symbioted shared grant "$G" ari lab beta member,discover,read,transfer,approve
symbiote transfer --client "$C" --session UUID --source alpha --path reports/build.txt \
  --destination beta --new-path inbox/build.txt
```

Read the preview and type `COPY` to confirm once within 60 seconds. Any other response denies. The destination parent must exist. Existing files are never replaced. Each transfer is one regular file up to 24 KiB. The gateway binds the preview to the account, client, session, worker roots, policies, paths, size and both revisions. The source worker reopens and compares the file before exporting its bytes. The destination checks the parent and vacancy again, stages privately and publishes with an atomic no-replace link. Cancellation before publication discards the staging file. A disconnect cannot reverse a completed copy. Inspect the destination before retrying an unconfirmed operation.

## Attended desktop on macOS

Install the packaged helper beside `symbiote-worker` under the signed-in user's control. On the target run `./symbiote-attended --setup` and grant Screen Recording and Accessibility permissions to the local helper in System Settings. Set `"desktop":true` in that worker's private configuration and restart it while the session is unlocked. The helper and permissions are checked before advertisement. Each operation also needs the account's read and desktop grants.

```sh
symbioted shared grant "$G" ari lab mac member,discover,read,desktop
symbiote desktop --client "$C" --worker mac --capture screen.jpg
symbiote desktop --client "$C" --worker mac --x 420 --y 280
```

The first command from the terminal requests a single reduced JPEG of the main display and writes it to a new private file. The second requests one left click in display points from the top left. The local panel names the requester and action. Only **Allow once** on the Mac starts the three-second countdown. Use **Stop** or Escape to withdraw. Consent expires within 20 seconds. Screen lock, sleep, a user switch, secure input, loss of the local panel, a missing heartbeat or loss of the worker connection stops the operation. Disconnect detection is lease-bound. Every new request needs a fresh local decision. Close private windows before approving a capture. Visible secrets can appear in an image. There is no keyboard, clipboard, credential-store access or continuous control.

Transfers and desktop actions use the paired terminal endpoint `POST /v1/device`. They cannot be requested by the model or approved by a browser cookie. The gateway records operation IDs, actor, client, segment, targets, a digest, expiry and status in `operations`. File and image bytes never enter chat, the model request or that audit table.

## Build and install

For [prebuilt downloads](../README.md#download), verify the signed checksums before extraction. To build a full gateway bundle, first run `rustup target add wasm32-unknown-unknown`, `npm --prefix web ci` and `npm --prefix web run build`. Run from the repository root with the Rust targets installed and Python 3.10 or newer. The package builder uses locked dependencies. Build full bundles natively or configure the target compiler and linker. Use Swift on macOS and LLVM Clang with llvm-ar for musl. Windows needs the Rust MSVC or MinGW toolchain. The static builds use rust-lld and link the outbound TLS client and filesystem journal.

```sh
rustup target add wasm32-unknown-unknown
python3 scripts/package.py x86_64-unknown-linux-gnu
python3 scripts/package.py aarch64-unknown-linux-gnu
python3 scripts/package.py aarch64-apple-darwin
python3 scripts/package.py x86_64-apple-darwin
python3 scripts/package.py x86_64-pc-windows-gnu
for t in aarch64-unknown-linux-musl riscv64gc-unknown-linux-musl armv7-unknown-linux-musleabihf; do
  rustup target add "$t"
  python3 scripts/package.py "$t"
done
```

Use `--worker-only` for a standalone outbound worker package on any listed full target. Musl always packages only that worker. Archives in `target/packages` have a SHA-256 sidecar and an internal file manifest. Compare the digest with a trusted copy before extraction. Use `sha256sum -c ARCHIVE.sha256` on Linux, `shasum -a 256 -c ARCHIVE.sha256` on macOS or `Get-FileHash ARCHIVE -Algorithm SHA256` on Windows. Local sidecars detect corruption. Published releases also include a Minisign signature over the full checksum file.

Extract to a private, versioned installation directory. Run `./symbioted up` (or `.\symbioted.exe up` on Windows) to initialize `~/.symbiote` and register with [Nexus](https://symbiote.nexus/), or follow the [shared guide](gateway.md) for offline/Tailscale setups. Keep state and credentials under the owner's account outside any workspace folder.

Linux uses systemd user units. macOS uses a LaunchAgent in the user's GUI session. Run the service under its designated account from the install directory. Install starts the service (`symbioted up`) and registers it for future logins. For Linux startup at boot arrange user lingering for the dedicated account. Use `gateway` instead of `agent` for a legacy standalone gateway state directory.

```sh
python3 service.py install agent "$HOME/.symbiote"
python3 service.py restart agent
python3 service.py stop agent
python3 service.py start agent
python3 service.py remove agent
```

On Windows use the owner's ordinary PowerShell session. The scheduled task runs `symbioted.exe up` with that user's limited token at logon. Retain the owner-only ACL on the state directory and credentials.

```powershell
.\service.ps1 install -Role agent -State "$HOME\.symbiote"
.\service.ps1 restart -Role agent
.\service.ps1 stop -Role agent
.\service.ps1 start -Role agent
.\service.ps1 remove -Role agent
```

Removal unregisters the service and leaves state untouched. Remove the install directory separately. To upgrade, first [verify the new release](../README.md#download) with the existing trusted key. Use the exact new tag with `scripts/download-release.py` from a trusted checkout or check the signature and SHA-256 manually. Stop the service, back up the gateway and retain the previous package. Install the new version against the same state, preserving worker identities, journals and roots. Upgrade the gateway before enabling new worker capabilities. Reinstall the prior package with its matching snapshot to roll back incompatible state changes.

## Publishing signed releases

The [release workflow](https://github.com/poisson-fish/symbiote/actions/workflows/release.yml) has read-only repository access. Push a reviewed tag matching the workspace version. A successful tag run leaves a `release-candidate` artifact for seven days. Keep the encrypted Ed25519 key off CI and outside source checkouts. Back it up offline and keep its passphrase separately. Never put the passphrase in shell arguments, environment variables or repository secrets.

On the signing machine use a clean checkout at that tag, with Cargo, Python 3.10+, GitHub CLI and Minisign installed. Review the commit, workflow and package checks. Compare `packaging/symbiote.pub` with the [Nexus key](https://symbiote.nexus/.well-known/symbiote.pub) and your saved copy. The first command checks the run and regenerates the manifest locally. The second repeats the checks, prompts for the key passphrase, verifies the signature and archives, then publishes. Replace `RUN_ID` with the numeric Actions run ID and `KEY_PATH` with the local encrypted key path.

```sh
python3 scripts/publish-release.py RUN_ID
python3 scripts/publish-release.py RUN_ID --sign-and-publish "KEY_PATH"
```

Tags with a prerelease suffix stay marked as prereleases. After publication, check the released assets using the saved verification key. Stop on an unexpected key change. Resolve it through an independent trusted channel before accepting new downloads.

## Retention and recovery

The `gateway-state.py` maintenance tool uses Unix file locks and is excluded from Windows bundles.

Install the `age` command on the gateway. Keep the decryption identity offline and separate from the encrypted backup. Use a private identity file with mode 0600. Run maintenance under the gateway account with its daemon stopped and no concurrent administration. The tool takes the daemon lock. In a source checkout the tool is under `scripts/`.

```sh
umask 077
python3 gateway-state.py backup "$G" "$HOME/gateway.age" --recipient "$AGE_RECIPIENT"
python3 gateway-state.py prune "$G" --days 90
python3 gateway-state.py prune "$G" --days 90 --apply
python3 gateway-state.py restore "$HOME/restored-gateway" "$HOME/gateway.age" --identity "$AGE_IDENTITY"
```

Retention is opt-in. The preview counts complete sessions whose newest turn is older than the chosen UTC-day cutoff. Applying it removes those sessions, their shares, turns, approvals, call records and events, and expired resolved device operations. Retain unresolved calls, worker journals and backups separately. No cleanup runs automatically.

The encrypted snapshot covers only the shared SQLite database, including account registrations, enrolled worker pins, grants and history. Preserve the gateway identity key and certificate, HTTPS key and chain, gateway settings, model profiles and secret files separately in protected storage. They are required to resume service. For the built-in worker, back up the private `local-worker/` directory as well. Browser provider metadata is in the database. Its API keys are separate UUID-named files in gateway state. Preserve those files with the matching snapshot or replace the keys after restore. A personal ChatGPT registration is specific to the host. On a replacement host, sign in again from gateway setup. Worker state for separately paired machines stays on each worker. Restore into a new directory on a clean host. The tool checks database integrity, removes browser and terminal sessions, invalidates invitations and discards pending decisions. It marks outstanding dispatches unknown. Reinstall the separate configuration and identity material with the original origin and permissions before starting. Startup closes interrupted runs and reconciles call IDs without replaying commands. Re-pair terminals and sign in again. Review grants and revocations made since the snapshot before exposing either listener.
