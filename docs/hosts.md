# Agent hosts and model selection

A terminal can use several independently paired agent hosts. Each chat stays on one host with one workspace and one model destination. Changing a preference affects future selection. Opening a chat by ID uses its recorded host.

## Choose the roles

A unified Symbiote agent (`symbioted up`) can host chats, share local project folders, and publish local or HTTPS model providers to every other agent in your Nexus team over pinned peer-to-peer mTLS. The default build includes all of these capabilities. For self-hosted or Tailscale deployments without Nexus, the commands below also support dedicated single-role builds with separate state.

| Role | Feature and command | Required setup |
| --- | --- | --- |
| Unified agent | Default (`gateway` + `remote-worker`) · `symbioted up` | Run `./symbioted up` and click the printed Nexus registration link. Configure folders, permissions, and fleet-shared models in Nexus. |
| Standalone gateway | `gateway` · `symbioted shared serve "$G"` | [Start the gateway](gateway.md#start-the-gateway). Omit `profiles` to accept only separately enrolled providers. Configure direct profiles explicitly to run inference here. |
| Dedicated provider | `remote-provider` · `symbioted shared connect-provider "$P"` | [Enroll the provider](gateway.md#enroll-a-provider) and [publish profiles](gateway.md#publish-profiles-and-pin-sessions). This is where credentials stay. |
| Static worker | `remote-worker` · `symbioted shared connect "$W"` | [Enroll the worker](gateway.md#enroll-a-worker) with a fixed root and local policy per workspace. The worker has the final decision on every tool. |

To run all three on one computer, build with `cargo build --locked --release -p symbioted --features remote-provider`. Start each service independently on the private network. For three computers, use [single-role builds](../README.md#build-a-single-role) with the same commands. For an offline chat without shared services, use [standalone mode](../README.md#try-it).

An existing worker machine can also host chats. Set up a new gateway identity and pair with its HTTPS origin. Worker enrollment grants no model, provider, agent or terminal access. Peer enrollment rejects the agent's key and rejects key reuse across roles. A worker inventory cannot register an agent or publish a model.

## Select a host and model

[Pair the terminal](gateway.md#give-each-client-a-scope) separately with each trusted gateway. Use a different credential file for each account and segment. Keep the files and host directory private. In this example both gateways grant access to a worker called `alpha`. The home gateway also grants `gpu/chat`.

```sh
umask 077
H="$HOME/.symbiote-hosts"
symbiote hosts --store "$H" add home --client "$HOME/.symbiote-home.json"
symbiote hosts --store "$H" add west --client "$HOME/.symbiote-west.json"
symbiote hosts --store "$H" list
symbiote shared --store "$H" --host home --list
symbiote hosts --store "$H" prefer home --provider gpu/chat
symbiote shared --store "$H" --worker alpha --new
```

The first added host becomes preferred. Each host starts with the `mock` selector unless you set a preference. A gateway without a granted mock needs an explicit model or a saved preference. Check the agent origin, worker, model, provider, billing owner and disclosure in the terminal before sending a prompt.

```sh
# Use west just for this chat. Leave home and its provider preference unchanged.
symbiote shared --store "$H" --host west --worker alpha --provider mock --new

# Change the preference, then reopen the original home chat.
symbiote hosts --store "$H" prefer west --provider mock
symbiote shared --store "$H" --session UUID
```

- `hosts list` queries each registered gateway. Unavailable entries contain only the local alias and availability. `shared --list` contacts the selected host alone. Neither command opens a session or calls a model.
- Without `--new`, selecting a worker opens the latest matching session or creates one. `--host` and `--provider` override the selection for this invocation. They never change preferences. A changed or revoked preferred model fails closed. Check the fresh listing before setting a new preference.
- `--session` ignores defaults and rejects worker or model overrides. The first time you open a chat from another terminal, supply `--host ORIGINAL_NAME --session UUID`. Unknown IDs are never broadcast. An offline or removed host cannot be replaced by another host with the same name.
- The private directory stores absolute client file references, route fingerprints, opaque host and model identifiers, preferences and one host pin per opened UUID. It stores no bearer tokens, certificates, model credentials or messages. Continue to use `--client FILE` for direct access and for other commands such as `share`.
- `symbiote hosts --store "$H" remove west` forgets the registration and clears the default if it was west. Session pins remain. [Revoke the paired client](gateway.md#give-each-client-a-scope) separately to end access. For a renewed pairing, remove the old registration and add the new file. The same agent certificate, HTTPS origin, account ID and segment restore the same route. A changed identity requires explicit verification and a new registration. No credentials or history are migrated.

## Use a personal Ollama Cloud subscription

The supported integration uses the [signed-in local Ollama application](https://docs.ollama.com/quickstart) on provider B and its [Chat Completions API](https://docs.ollama.com/api/openai-chat-completions). [Ollama Cloud](https://docs.ollama.com/cloud) runs inference off-device. Check the [service terms](https://ollama.com/terms), applicable model license and [plan usage](https://docs.ollama.com/cloud/usage) before enabling it. Only use this for the subscriber's own authorized work. For personal ChatGPT plan access on the gateway itself, see [gateway subscriptions](gateway.md#chatgpt-plans-and-google-ai-subscriptions).

1. Dedicate an isolated Ollama installation on B to that subscriber. Restrict access to the loopback service. Ollama's local API trusts local callers. Use one provider state root for this installation. On a shared machine, isolate the service from other users and workers, for example in a dedicated VM. The provider operator is responsible for matching the signed-in vendor account to the authorized Symbiote account.
2. Sign in on B with [`ollama signin`](https://docs.ollama.com/cli). Keep Ollama on `127.0.0.1:11434`. Use a supported `:cloud` model. The adapter takes no endpoint, API key, cookie, sign-in URL or token.
3. After [provider enrollment](gateway.md#enroll-a-provider), configure `$P/provider.json` on B. Replace the example address, fingerprint and UUID. The fingerprint is A's verified mutual TLS identity. Get the UUID on A with `symbioted shared account-id "$G" ari`.

```json
{
  "enabled": true,
  "provider": "gpu",
  "gateway": "100.64.0.42:9443",
  "profiles": {
    "plan": {
      "owner": "ACCOUNT_UUID",
      "owner_issuer": "GATEWAY_FINGERPRINT",
      "billing_owner": "ari",
      "subscription": {
        "adapter": "ollama_cloud",
        "model": "gemma4:cloud",
        "context_tokens": 8192
      }
    }
  },
  "grants": [
    {"issuer": "GATEWAY_FINGERPRINT", "account": "ACCOUNT_UUID", "profiles": {"plan": ["lab"]}}
  ]
}
```

4. Start or restart B. On A, grant `model-gpu/plan` alongside the [required worker grants](gateway.md#give-each-client-a-scope). From the terminal, list models and select `--provider gpu/plan --new` with the intended worker. Confirm `hosted https://ollama.com`, `subscription` and `prompt_only`. Only conversation context is eligible. The adapter sends no tool schemas or workspace observations.

All subscription aliases in the same policy must identify one subscriber by both issuer and UUID. A null owner, missing issuer or conflicting subscriber hides the subscription profiles. Sharing a chat never shares the subscription. Regular API-key and local profiles use their own entries in `profiles.json`. Keep Ollama cloud model tags out of ordinary local profiles. The default Ollama port rejects them.

Discovery reads local configuration without testing sign-in. A listed provider can still need authorization. On [HTTP 401 or 403](https://docs.ollama.com/api/errors), the run pauses with a fixed message. Check access, sign in again on B with the same account and explicitly submit another request. No vendor error body or sign-in link is forwarded. There is no automatic retry or key fallback. The [quota journal](gateway.md#set-quotas-on-b) conservatively retains failed reservations. To disable this integration, remove the publication and its grants, restart B and use `ollama signout` there.

## Check the configuration

The Linux checks in [Verify](../README.md#verify) run [host selection and subscriber tests](../scripts/check_phase8.py) with the combined and split builds. [The split script](../scripts/check-phase7.sh) also runs [the topology check](../scripts/phase8_devices.py) on an internal Docker network with disposable identities, a simulated HTTPS vendor and no published ports.

See [provider testing](provider-testing.md#three-machine-rehearsal) to check the same setup on separate machines. The simulated endpoint does not test a real subscription.
