# Self-hosted relay

For managed remote access, use [Nexus relay in guided setup](gateway.md#guided-setup). It handles the public HTTPS connection and coordinator certificate automatically. The steps below cover the separate, manually configured private relay.

You can run one coordinator and relay for several gateways. Every device, including the gateway, opens an **outbound** connection. The terminal, provider and worker can choose their routes independently. Direct [Tailscale](gateway.md#prepare-the-private-network) and [standalone](../README.md#try-it) commands keep their defaults.

The relay supports a Unix terminal, a Linux, macOS or [Windows x64 gateway](windows-and-wsl.md#host-a-native-gateway) and the existing outbound roles. Keep it on a private network. There is no hosted account, public listener, arbitrary TCP forwarding, automatic route selection or push notification service. The browser and native phone apps still need their usual private routes.

## Trust model

| Boundary | Authority and visible information |
| --- | --- |
| Coordinator | Its local registry assigns one destination gateway to each link identity. It sees the public link certificates, pins, assignments, socket addresses, presence, timing and volume. It can deny service, drop traffic or lie about availability. |
| Customer gateway | Its separate local registry admits specific link certificates to either HTTPS or the worker/provider listener. The device must prove possession of its key. The gateway never imports approvals from the coordinator. A coordinator account reset or a new routing entry cannot add a trusted identity. |
| Customer device | The device pins both the coordinator and the intended gateway link. Discovery is a hint about that gateway alone. Device and model discovery, account authentication, grants, history and reviews stay inside the application. |
| Application | The normal HTTPS origin and client credential, or the existing pinned worker/provider mutual TLS and invitation, are still required. The agent sees history, the selected provider sees inference content and the worker enforces local policy. |

The [transport](../symbioted/src/shared/relay.rs) uses rustls mutual TLS 1.3 on each connection to the coordinator. The gateway opens one outbound connection. The relay uses [HTTP/2 flow control](../symbioted/src/shared/relay/mux.rs) on that connection to carry one independent stream per device connection. Inside each stream the device and gateway perform a second mutual TLS 1.3 handshake with separate protocol names and exact leaf checks. The relay has neither customer private key. The normal HTTPS or role protocol runs inside that channel. Discovery, stream setup, flow control, resets and presence probes carry only transport metadata. The device fingerprint for each assignment must match its inner certificate. No session ID, bearer token, invitation, prompt, file, approval, model result or provider secret belongs in a registry, notification or service log.

Keep the coordinator under a separate service account from customer roles. A compromised customer endpoint can exercise its own permissions. Keep credentials and all state outside exported workspaces. Do not give the coordinator access to the gateway state, link keys, browser session or model configuration.

## Set up a private relay

Use a build with the `gateway` feature for the relay, gateway and Unix terminal helper. The single-role `remote-worker` and `remote-provider` builds include their own outbound link support. For a combined Unix build run `cargo build --locked --release --workspace --features symbioted/remote-provider`. Use the same revision everywhere.

Prepare the [gateway](gateway.md#start-the-gateway), [worker](gateway.md#enroll-a-worker) and [provider](gateway.md#enroll-a-provider) as usual. The examples use their existing state paths `$G`, `$W` and `$P`. Keep the stable HTTPS origin, certificate and agent identity. For initial browser sign-in and pairing, keep the direct private listener available. To try the entire flow offline first, see [verification](#test-the-relay).

### 1. Generate separate keys

Run each command under the account that will use the key, in a fresh owner-only directory. Use `umask 077` in every shell. The first machine runs the coordinator. The other four commands run on the named customer devices.

```sh
# Coordinator
R="$HOME/.symbiote-relay"
symbioted shared relay-init "$R"

# Agent host
A="$HOME/.symbiote-agent-link"
symbioted shared relay-identity "$A"

# Worker
WL="$HOME/.symbiote-worker-link"
symbioted shared relay-identity "$WL"

# Provider
PL="$HOME/.symbiote-provider-link"
symbioted shared relay-identity "$PL"

# Unix terminal
T="$HOME/.symbiote-terminal-link"
symbioted shared relay-identity "$T"
```

Each command creates `identity.key` and `identity.pem` and prints the certificate SHA-256 fingerprint. Keep the key where it was generated. Exchange only public PEM files and verify the printed fingerprints with the device owner through an independent channel. Replace the uppercase pins and example paths below.

### 2. Register routes and approve devices

On the coordinator, install the four customer public certificates as `agent.pem`, `worker.pem`, `provider.pem` and `terminal.pem` in a local administration directory. From there run the following commands. Replace the address with an explicit private IPv4 address reachable by all participants. Restrict the port in the host firewall. The service accepts loopback, RFC 1918 and the Tailscale IPv4 range.

```sh
symbioted shared relay-register "$R" agent.pem AGENT_PIN
symbioted shared relay-register "$R" worker.pem WORKER_PIN AGENT_PIN
symbioted shared relay-register "$R" provider.pem PROVIDER_PIN AGENT_PIN
symbioted shared relay-register "$R" terminal.pem TERMINAL_PIN AGENT_PIN
symbioted shared relay-list "$R"
symbioted shared relay-serve "$R" 10.20.0.5:7443
```

On the **customer gateway**, independently verify the three device certificates. Use their public copies to authorize the application channel for each device.

```sh
symbioted shared relay-allow "$A" peer worker.pem WORKER_PIN
symbioted shared relay-allow "$A" peer provider.pem PROVIDER_PIN
symbioted shared relay-allow "$A" client terminal.pem TERMINAL_PIN
symbioted shared relay-list "$A"
```

`peer` leads to the existing mutual TLS listener. Its pinned application certificate distinguishes worker from provider. `client` leads to the existing HTTPS service. Neither command issues an account grant, application invitation or bearer token.

### 3. Configure the outbound links

In **each** of `$A`, `$WL`, `$PL` and `$T`, put the coordinator's public certificate in `relay.pem`. In the three non-agent directories also put the agent link's public certificate in `agent.pem`. Save the following as `link.json` with mode 0600 in all four directories. The agent uses its own link fingerprint as `agent`. These fingerprints are independent of the gateway application identity in `gateway.pem`.

```json
{
  "address": "10.20.0.5:7443",
  "relay": "RELAY_PIN",
  "agent": "AGENT_PIN"
}
```

Run each long-lived command in its own shell or service. Replace an existing process for that role. Two running processes cannot own the same state directory.

```sh
# On the agent, keep the private listeners and add outbound relay support.
symbioted shared serve "$G" --relay "$A"

# On the worker and provider, force the chosen link.
symbioted shared connect "$W" --relay "$WL"
symbioted shared connect-provider "$P" --relay "$PL"

# On the terminal, check the assigned gateway and start the socket helper.
symbioted shared relay-discover "$T"
symbioted shared relay-client "$T"
```

Discovery returns only the configured agent fingerprint and whether the relay has a registered gateway connection. It makes zero model calls. For a [named provider host](gateway.md#share-a-profile-across-agent-hosts), put its name before `--relay` and give each host a separate link. For independent worker consent or terminal access, use distinct non-root numeric service UIDs on worker and gateway. The gateway conservatively reports its UID because a relayed connection hides co-location.

### 4. Pair and use the terminal

Pair a separate client file. Confirm the displayed code through the trusted browser as in [client setup](gateway.md#give-each-client-a-scope). Add `--ca FILE` when using a private HTTPS issuer.

```sh
C="$HOME/.symbiote-relayed.json"
symbiote pair --origin https://gateway.example.test:8443 --ip 100.64.0.42 \
  --segment lab --label laptop --client "$C" --relay-socket "$T/client.sock"
symbiote shared --client "$C" --list
symbiote shared --client "$C" --worker alpha --provider gpu/chat --new
```

The terminal saves the absolute Unix socket path. Keep the helper running. [Host preferences](hosts.md#select-a-host-and-model) include this path in the local route pin. If the relay fails the client never dials the IP instead.

For an outbound-only agent, stop the mixed gateway and run `symbioted shared serve "$G" --relay-only "$A"`. This opens neither gateway TCP listener. Keep the original application addresses for identity verification, including the Tailscale-range IPv4 certificate name used by workers and providers. They need no route to that IP in this mode. Browser sign-in and the usual browser confirmation need the private HTTPS listener again.

## Configure idle presence

After 240 seconds without authenticated input the gateway sends an HTTP/2 ping on its shared connection. Traffic from any assigned device can postpone this ping. Workers and providers independently probe the gateway through their authenticated application connections. Traffic on another stream cannot keep a missing role online or extend its execution lease. A silent connection expires after the configured interval plus five seconds. EOF or revocation can end it sooner.

To adjust an outbound link, set the optional integer `presence_seconds` in its `link.json` and restart that role. The range is 5–240 seconds. Omitting it selects 240 seconds on relayed links. Direct roles still use 60 seconds. The agent setting applies to the shared connection. The individual worker and provider settings apply to those roles. The upper bound leaves time for a reply inside the relay's 260-second per-direction stream read timeout. This allows up to 245 seconds of stale idle presence by default. If a NAT, firewall or mobile path drops an idle connection sooner, use a shorter interval on the affected links and [measure it again](relay-traffic.md#repeat-the-traffic-check). Short-lived terminal connections use no idle probe.

## Compatibility and rollback

Use the same build for the coordinator, gateway, terminal helper, worker and provider. The gateway registers one outbound connection. The relay assigns a new HTTP/2 stream for each device. A successful discovery alone does not verify that a device can complete a connection.

To roll back, stop submissions and finish or cancel active work. Stop all roles and the relay. Preserve link directories, registries, pinned certificates, revocations and outcome journals. Check registry size and presence settings against the version you are restoring. Restore matching binaries across participants, start the coordinator and gateway, then start the worker, provider and terminal helper. Verify discovery, device approvals and current grants before resuming.

## Revoke and recover

1. On the gateway run `symbioted shared relay-revoke "$A" DEVICE_PIN`. This withdraws the customer approval even if the relay operator keeps forwarding traffic.
2. On the coordinator run `symbioted shared relay-revoke "$R" DEVICE_PIN`. Revoking an agent there removes its dependent registrations. Both processes recheck the local registry every 250 ms and close affected connections. Missing or unreadable registry state fails closed.
3. For a lost device, also withdraw its independent application access. Use `shared clients` and `shared revoke-client`, `shared unpair` or `shared unpair-provider` on the gateway as appropriate. Remove any corresponding private network grants. Rotate compromised keys using fresh directories and verified public certificates.

When coordination stops, live relay sockets close. The agent and worker retry their configured routes independently. The retry delay starts at 0.5–1 second and doubles up to 7.5–15 seconds, with fresh jitter on each attempt. Restart a disconnected provider explicitly. The existing worker lease, journal, approval expiry and [provider recovery rules](gateway.md#troubleshoot-and-roll-back) still apply. Inspect uncertain outcomes before submitting another request. Disconnection cannot undo a completed effect.

For independent access keep a separately paired direct client and configure direct roles using the ordinary commands without `--relay`. A mixed gateway continues serving private listeners while coordination is unreachable. Restart with `symbioted shared serve "$G"` to remove relay support entirely. Restart after changing link settings or identity files. Registry changes apply live.

## Measure traffic

Snapshots are owner-only JSON files updated about once a second. Counters start over with the service. The registry and each relay snapshot are limited to 512 KiB. The application frame limit remains 64 KiB. The coordinator permits 512 simultaneous sockets. Each gateway maintains one outbound socket for up to 64 simultaneous streams. Each side has an eight-entry assignment queue. Five-second setup and forwarding write deadlines and [per-stream flow control](relay-traffic.md#multiplex-authenticated-streams) bound stalls. A busy or offline gateway can refuse a new connection.

| File | Counters | How to interpret them |
| --- | --- | --- |
| `$R/metrics.json` | `connections`, `disconnects` | Admitted TCP sockets and closures, including handshake failures. Subtract closures to get open sockets at the snapshot. |
| Same | `inbound_bytes`, `outbound_bytes` | TCP payload read and written by the relay, including outer TLS. Their sum covers setup, idle and traffic bytes. For IP headers, acknowledgments and retransmissions use the [Linux traffic check](relay-traffic.md). |
| Same | `setup_bytes`, `registrations`, `discovery_queries` | Outer TLS and operation setup, agent connection registrations and discovery. A worker reconnect adds one socket and one circuit. |
| Same | `idle_bytes` | Agent socket traffic while no stream slot is occupied. Includes HTTP/2 startup, idle probes and any trailing control frames. |
| Same | `circuits`, `traffic_bytes` | Cumulative assigned streams and TCP payload on device streams and the active agent socket. Includes inner handshakes, shared control and application heartbeats. |
| Same | `streams` | One entry per open circuit, keyed by a process-local serial. `inbound_bytes` and `outbound_bytes` are cumulative across both legs. `inbound_delta` and `outbound_delta` cover the interval since the previous sample or opening. Closed streams leave the live view. Their bytes remain in the aggregate. |
| Same | `relayed_inbound_bytes`, `relayed_outbound_bytes`, `relayed_bytes` | Encrypted stream bytes read and accepted for forwarding inside outer TLS. The last field is an alias for outbound bytes. Never add these to the socket totals. |
| `$A/leases.json` | `agent_probes`, `idle_beats`, `starts`, `renewals` | Successful agent ping exchanges, replies to idle worker probes, job starts and explicit active renewals on relayed links. These counts stay on the agent. Only a current, authorized renewal extends the worker's two-second lease. |
| Same | `worker`, `provider` | Each records `control_frames`, `control_bytes`, `data_frames` and `data_bytes` in both directions together after welcome. These are encoded role messages before WebSocket framing. Direct links, enrollment and terminal HTTPS are excluded. |

For each of `setup`, `idle` and `traffic`, the two directional fields sum to the original total. For example, `setup_inbound_bytes` plus `setup_outbound_bytes` equals `setup_bytes`. Read and write counts include successful partial transfers even if a later write or flush fails. On the agent leg a stream write counts when HTTP/2 accepts the bytes under flow control. This does not certify remote delivery. Shared framing and outer TLS appear only in socket counts. The live view carries no owner claims, fingerprints, application IDs or contents.

## Test the relay

Run `cargo test --locked -p symbioted --lib shared::relay`. On Linux with Docker, build the combined binaries above in debug mode by omitting `--release`, then run `scripts/check-phase9.sh`. The [transport tests](../symbioted/src/shared/relay/tests.rs) observe both directions at the inner TLS boundary, verify delivery, check for plaintext markers and reject a substituted gateway. The [offline rehearsal](../scripts/check_phase9.py) disables external networking and checks that neither gateway port accepts connections during the forced run.
