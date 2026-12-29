# Relay traffic and connection limits

## Multiplex authenticated streams

The relay uses **three persistent outbound TCP connections** in the reference deployment. The agent, worker and provider each maintain one. The Unix terminal helper opens a short-lived device connection per local request. Adding a terminal stream leaves all three persistent sockets in place.

The [coordinator](../symbioted/src/shared/relay/coordinator.rs) authenticates both outbound connections and looks up the device's assigned gateway in the operator registry. The [agent](../symbioted/src/shared/relay/agent.rs) initiates TCP and serves HTTP/2 over that connection. The coordinator opens a fixed `POST /link` stream and supplies the authenticated device fingerprint. Each request and response body carries one direction of the same encrypted byte stream. No caller chooses a host or port.

Before delivering a stream, the agent checks the inner mutual TLS certificate against the assignment and the customer's own approval. That approval selects HTTPS or the role listener. The device independently checks the exact agent certificate. Application authentication, role certificates, workspace and model grants still apply. See [protocol compatibility and rollback](relay.md#compatibility-and-rollback).

| Limit | What happens under load |
| --- | --- |
| 512 TCP sockets per private relay, 64 streams per gateway | The relay rejects duplicate live gateway connections and refuses excess assignments. The relay assignment queue and agent application handoff each hold eight entries. |
| 64 KiB receive credit per stream, 4 MiB per connection, per direction | The [HTTP/2 adapter](../symbioted/src/shared/relay/mux.rs) returns credit as the reader consumes bytes. Writes reserve credit before sending at most 16 KiB at once. The HTTP/2 send buffer limit is 64 KiB per stream. |
| One 16 KiB relay copy buffer and 64 KiB of agent pipe capacity per direction | Each stream has a separate task and bounded application handoff. TLS, framing and OS buffers are additional. Setup and forwarding writes have five-second deadlines. |
| Connection loss | A stream reset, timeout or individual revocation closes that stream. Losing the underlying TCP connection ends every stream on it. TCP packet loss can delay all streams on the same connection. |

### Read live stream usage

Sample the owner-only [relay metrics](relay.md#measure-traffic) about once a second. For example, after a 1,000-byte encrypted request is forwarded, a subsequent 200-byte reply on the same stream advances both `inbound_delta` and `outbound_delta` by 200. The cumulative stream counters now show 1,200 bytes in and 1,200 out. A partial forward advances egress only by the accepted prefix.

The `streams` map contains only open circuits. Opaque local serials expire on close. Cumulative relay totals include streams that start and finish between samples. The sampling windows are independent of application events. Shared HTTP/2 headers, ping traffic and outer TLS belong to socket accounting.

## Separate presence from execution

The gateway sets the relayed idle interval to **240 seconds** by default. Each worker and provider probes independently after that much silence. Direct connections retain the 60-second interval. The agent probes its shared connection only after a quiet interval. Activity on any stream postpones that connection probe. On role connections the gateway replies while idle. During a job or inference request, the active protocol supplies liveness instead. Authenticated traffic and transitions between idle and active restart the [presence timer](../symbioted/src/shared/presence.rs). No management request, database write or model call is needed to refresh it.

| Condition | Behavior |
| --- | --- |
| Ready after idle | The gateway can dispatch immediately after checking the current enrollment, grants and deadline. Active peer liveness starts with a fresh two-second window. |
| Silent peer | A missing response expires the idle connection five seconds after the probe is due. The receiver also expires a silent sender. Discovery can be stale until then. |
| Worker executing | The [gateway](../symbioted/src/shared/hub.rs) rechecks access every 250 ms. Only a `Renew` with the current job ID can extend the [worker lease](../symbioted/src/shared/node.rs). Terminal input travels separately. The watchdog signals cancellation after 1.75 seconds without renewal, reserving 250 ms for cleanup. A cancelled or expired lease stays closed. |
| Provider executing | The two-second active liveness window, HTTP deadline, cancellation and stream credit checks remain independent. Presence cannot extend an inference deadline or a pending approval. |
| Revocation and recovery | Local registry, enrollment and policy checks continue every 250 ms while idle. Workers and the agent retry with jitter and a 15-second cap. Providers require explicit restart. Reconnect never repeats an effect or inference. |

See [idle configuration](relay.md#configure-idle-presence) and [rollback](relay.md#compatibility-and-rollback) before upgrading.

## Repeat the traffic check

Build on Linux with Docker and run from the workspace root. The sample duration applies to **each** of the three idle windows. Use a multiple of the presence interval for comparisons. Samples shorter than one interval can be silent, so the meter omits their monthly projections. Omit both settings to run the usual [private relay rehearsal](relay.md#test-the-relay).

```sh
cargo build --locked --workspace --features symbioted/remote-provider
SYMBIOTE_RELAY_SAMPLE_SECONDS=240 scripts/check-phase9.sh
SYMBIOTE_TEST_PRESENCE_SECONDS=60 SYMBIOTE_RELAY_SAMPLE_SECONDS=60 scripts/check-phase9.sh
SYMBIOTE_TEST_PRESENCE_SECONDS=5 SYMBIOTE_RELAY_SAMPLE_SECONDS=11 scripts/check-phase9.sh
SYMBIOTE_TEST_PRESENCE_SECONDS=90 SYMBIOTE_RELAY_SAMPLE_SECONDS=90 scripts/check-phase9.sh
SYMBIOTE_TEST_PROVIDER=1 scripts/check-shared.sh
cargo test --locked -p symbioted --features remote-provider --lib shared::
```

The [rehearsal](../scripts/check_phase9.py) uses a disposable Linux network namespace with external networking disabled. One relay, one agent host, one worker, one provider and a terminal run under separate service accounts on one kernel. The model endpoint is a local HTTPS fixture. The agent has no listening TCP ports during the forced run. All device traffic crosses the relay on IPv4 loopback.

To exercise separate role builds, put the gateway binary in `DIR/symbioted`, the CLI in `DIR/symbiote` and the remote worker and provider builds in `DIR/worker` and `DIR/provider`. Use a repository-relative directory and run `SYMBIOTE_TEST_SPLIT=1 scripts/check-phase9.sh DIR`.

Each `TRAFFIC` line contains one JSON object with UTC timestamps, monotonic elapsed time, the probe interval, socket counts and byte deltas. Use only a run that passes through the final independent private and standalone checks. The windows exclude pairing, reachability checks and deliberate failures between samples. Linux CI uses 11-second windows with five-second probes. After measurement it suspends the worker without closing TCP, checks that the gateway drops its stale presence while the provider remains available, then resumes the worker and verifies recovery without replay.

* **Standby** measures the single waiting agent connection. Each role adds one device connection and one logical stream on the agent connection.
* **Idle** excludes terminal traffic. A new socket or stream, disconnect, discovery query, role data frame, job start or renewal invalidates the sample. The meter compares the sum of live stream counter changes with the relay aggregate in each direction. The test checks both roles after idle and uses them for a reviewed edit.
* **Active control** holds the worker at local confirmation for about three seconds. Only control messages pass during the hold, including renewals and background beats. The windows on either side measure the request, review, edit and replay with the terminal connected.
* **Setup and reconnect** include background traffic on existing sockets while counters settle. Use `setup_bytes` to isolate the outer TLS and routing cost. Only the worker redials in the reconnect window. The provider and agent stay connected.

## Run the fleet check

Use the same Linux binaries and Docker setup as the [single deployment](#repeat-the-traffic-check). This short loopback test uses disposable gateways, workers and providers.

```sh
SYMBIOTE_SOAK_GATEWAYS=3 SYMBIOTE_SOAK_SECONDS=12 SYMBIOTE_TEST_PRESENCE_SECONDS=5 scripts/check-phase954.sh
```

Each deployment uses separate credentials. Check the connection and stream counts during the idle window. After that window, each gateway must find its worker and provider and complete a reviewed edit. The fixture measures local traffic. Network latency, NAT timeouts and packet loss on real routes can differ.
