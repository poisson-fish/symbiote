# Testing a model provider

The gateway on A owns history and approvals. Provider B owns the model endpoint, credential and shared quota. Worker C owns the workspace, journal and final execution decision. See [enrollment](gateway.md#enroll-a-provider), [quota settings](gateway.md#set-quotas-on-b) and [disablement and recovery](gateway.md#troubleshoot-and-roll-back).

## Automated checks

From the repository root, follow [Verify](../README.md#verify) with Linux, Docker and nested user namespaces available for the integration checks. Include the remote-provider feature in the Rust suite.

```sh
cargo test --locked -p symbioted --no-default-features --features remote-provider --lib
cargo test --locked -p symbioted --features remote-provider
cargo build --locked --workspace --features symbioted/remote-provider
SYMBIOTE_TUI=target/debug/symbiote python3 scripts/check-harness.py target/debug/symbioted
python3 scripts/check-agent-load.py target/debug/symbioted
python3 scripts/check-parallel.py target/debug/symbioted
SYMBIOTE_TUI=target/debug/symbiote SYMBIOTE_PROVIDER=target/debug/symbioted \
  python3 scripts/check-provider.py target/debug/symbioted -v
SYMBIOTE_TEST_PROVIDER=1 scripts/check-shared.sh
scripts/check-phase7.sh
```

Run the three agent checks in order on a machine with the local gateway port available. They use temporary SQLite state and a loopback streaming provider. The first checks file review, live concurrency limits, explicit authorization at zero, serial child sessions, parent cancellation, approval waits and the final response budget. The load check fills all 32 ordinary run slots, then verifies that every child can still complete. It also interrupts a review, restarts the gateway and checks that replaying the original request does no work. Both checks must pass before testing parallel execution. The third check holds two child requests open simultaneously, decides their approvals independently, resizes a live provider and exercises cancellation, restart and aggregate budget limits.

The combined and separate builds use disposable service accounts, pinned certificates, paired terminals, two gateways and fresh worker roots. Both exercise a scripted loopback endpoint and a simulated hosted HTTPS endpoint. The split script also freezes A after approval, lets C commit using local consent and restarts A to check journal reconciliation. The fixture uses synthetic certificates to inspect actual gateway-to-worker frames. Never point the harness at a deployed gateway or its keys.

To replace the scripted loopback **edit** with a live model, first make the llama.cpp server image and a tool-capable GGUF available locally. Supply an absolute, read-only model path readable by container UID 1003. The script uses the local `ghcr.io/ggml-org/llama.cpp:server` image with pulling disabled. It shares a network-disabled namespace with the harness and binds only to loopback.

```sh
SYMBIOTE_PHASE7_GGUF=/absolute/path/to/model.gguf scripts/check-phase7.sh
```

Record the model and image revisions separately. A prose response, an extra call or a different tool request fails the edit check. The script never substitutes a scripted answer after a live-model failure.

## Three-machine rehearsal

Use three customer-controlled test machines with a verified private Tailscale route. Keep internet egress off for the local run while preserving the private links. Use synthetic prompts, disposable identities and separate fresh workspaces for each pass. Do not use real vendor credentials or production repositories.

1. Record the source revision, any local changes, platforms, model revision and feature sets. Build `symbiote` for the paired terminal and build `symbioted` with [one role](../README.md#build-a-single-role) per machine. Use `gateway` on A, `remote-provider` on B and `remote-worker` on C.
2. [Prepare A](gateway.md#prepare-the-private-network) with a direct mock, two registered accounts and two paired clients. [Enroll B](gateway.md#enroll-a-provider) as `gpu`. Allow only the selected account on a personal profile. [Enroll C](gateway.md#enroll-a-worker) with a fresh worker name and identity per workspace. Enable `patch` and independent local confirmation. Create a file named `example` containing exactly `original` and a newline in each root.
3. On B, run a local tool-capable model and [publish](gateway.md#publish-profiles-and-pin-sessions) a `local` profile with the actual loopback URL, model ID, `destination` set to `local`, `outbound` set to `workspace` and `features` set to `["patch","usage"]`. Confirm that the local endpoint can report its request count. Keep the simulated vendor stopped during this pass.
4. For the HTTPS pass, create a fresh private directory on B outside all workspaces. From the source checkout, run the [synthetic vendor](../scripts/phase7_vendor.py) in the foreground. It creates a new synthetic key once and prints counts and outcomes only. Use a new directory on restart.

```sh
umask 077
V=$(mktemp -d)
symbioted shared identity "$V" 127.0.0.1
python3 scripts/phase7_vendor.py "$V"
```

Add the following `vendor` entry to B's private `profiles.json`, substituting absolute paths. This manual fixture uses local HTTPS on B. The automated hosted fixture checks the non-loopback HTTPS path. Publish `vendor` to the intended account and restart the provider explicitly.

```json
{
  "vendor": {
    "model": "rehearsal",
    "destination": "local",
    "endpoint": "https://127.0.0.1:8444/v1",
    "ca_file": "/absolute/vendor/identity.pem",
    "secret_file": "/absolute/vendor/synthetic.key",
    "features": ["patch", "usage"],
    "context_tokens": 4096,
    "outbound": "workspace"
  }
}
```

### Run each pass

Use `WORKER` for the new worker label and `PROFILE` for `local` or `vendor`. On A, use the gateway directory `G` and the paired terminal's private client file `C`.

```sh
symbioted shared grant "$G" ari lab "$WORKER" \
  "member,discover,read,history,manage,output,approve,patch,model-mock,model-gpu/$PROFILE"
symbiote shared --client "$C" --list
symbiote shared --client "$C" --worker "$WORKER" --provider "gpu/$PROFILE" --new
```

- Check the device, origin, billing owner, model, disclosure and features before submitting. Listing and opening should leave the endpoint count unchanged.
- Ask “Call patch once with path example, before original and after changed. After success reply only DONE.” Review the exact diff. On a denial trial press **N**. Expect one request, zero edits and no follow-up. Use a fresh session for approval.
- For the approved trial press **Ctrl+Y** only for that exact replacement. On C, run `symbioted shared consent "$W"`, inspect the proposal and type `YES` once. Expect two endpoint requests, one applied edit, one completed worker journal entry and one matching `applied` outcome in `symbioted shared outcomes "$G"`. Reopen from the other paired client and check for zero additional requests.
- Give the other account only the required source permissions and a contributor share. Without its own model grant it must have history only. Verify zero endpoint calls. Revoke a live provider grant and check that no additional action or request reaches C or the model.
- On disposable negative trials press **Esc** while streaming, stop B before submitting, interrupt B after the first delta and stop B during review. Reconnect B and reopen by session ID after each trial. Check the terminal notices, stale decision rejection, unchanged workspace and absence of automatic calls to any endpoint. Inspect B's usage journal for unresolved reservations. Follow [rollback](gateway.md#troubleshoot-and-roll-back) to open a new mock session.
- For a lost worker reply, suspend A after gateway approval while C waits for local consent. Approve on C within the lease, confirm the journal result, then terminate and restart the disposable gateway before it receives the reply. Reconnect B explicitly. Expect one reconciled result, no second edit and no automatic inference. If the outcome stays unknown, preserve it and inspect C.
- Check credential isolation locally on each machine. Confirm only B supplied authorization to the simulator. Compare synthetic-key fingerprints locally if needed. Keep key material, raw logs, names, addresses and prompt content out of shared test reports.
