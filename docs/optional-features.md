# Prompt revisions, phone clients and Linux terminals

Use a [shared gateway](gateway.md) and a separately paired client. Standalone behavior and the default worker inventory stay unchanged. The examples use gateway state `$G`, worker state `$W`, paired terminal credential `$C` and shared session UUID `$S`. Keep these files outside every exported workspace and use separate non-root OS accounts for co-hosted workers and gateways when enabling independent consent or a Linux interactive terminal. For model-driven PowerShell and Unix shell commands, see [agent commands](gateway.md#agent-commands).

| Feature | Enable | Disable or undo |
| --- | --- | --- |
| Reviewed preferences | Select `review` for your workspace | Reject the proposal, roll back or select `off` |
| Automatic preferences | Select `auto --confirm` | Select `off` immediately, then inspect history and restore content |
| Native client | Install and confirm a pairing in your signed-in browser | Revoke that client UUID at the gateway |
| Selected phone file | Grant the phone tool and choose one file on the phone | Stop sharing, leave the foreground or revoke the grant |
| Interactive shell | Enable Linux worker policy, grant `terminal` and consent at both ends | Type `/stop`, create the local stop file, remove the grant or disable worker policy |

## Personal prompt revisions

Start a chat with a named Chat Completions profile configured for workspace data. The scripted mock never asks to edit prompts. Use the session ID shown in the terminal. You can manage your owner profile even while automatic changes are disabled.

```sh
symbiote prompt --client "$C" --session "$S" show
symbiote prompt --client "$C" --session "$S" profile "Explain the reasoning behind each test."
symbiote prompt --client "$C" --session "$S" review
```

Ask the model to remember a style preference such as “Use concise replies.” The edit tool can replace the addendum with up to six distinct [supported sentences](../symbioted/src/protocol.rs). The separate reason is limited to 256 UTF-8 bytes and stays out of future system instructions. The owner profile accepts up to 1,024 UTF-8 bytes. Never put secrets in either layer. Both are sent to the selected model and could influence replies visible to collaborators.

With a selected [chat approval profile](chat.md#approval-profiles), enabled edits use the session approval flow. Restricted asks inline, Read Only blocks edits and Turbo approves without prompting. The mode must still permit editing.

Without a selected profile, in review mode the run can finish while a proposal awaits a decision. Inspect the reason and diff, then use the proposal UUID from `show` to accept or reject once.

```sh
symbiote prompt --client "$C" --session "$S" show
symbiote prompt --client "$C" --session "$S" accept PROPOSAL_UUID
symbiote prompt --client "$C" --session "$S" reject ANOTHER_PROPOSAL_UUID
```

Each run pins the active revision at submission. Instructions combine the product text, the initiating account's profile and the enabled addendum. The gateway derives ownership from the authenticated client, including on a contributor's turn. Revisions are scoped by account, segment, immutable worker workspace binding and model destination. They live in the gateway database. Prompt history persists across chat pruning. Keep backups private.

### Automatic mode and rollback

```sh
symbiote prompt --client "$C" --session "$S" auto --confirm
symbiote prompt --client "$C" --session "$S" history
symbiote prompt --client "$C" --session "$S" compare 5
symbiote prompt --client "$C" --session "$S" off
symbiote prompt --client "$C" --session "$S" rollback 5
symbiote prompt --client "$C" --session "$S" reset
```

Automatic mode accepts valid preferences without review. Untrusted content in the chat could prompt a model to request such a change. Use review mode when you want to inspect each proposal. The edit schema has no fields for profile ownership, permissions, tools, budgets, credentials or mode.

Changing a revision invalidates pending proposals and prevents a running turn from committing another change against the old revision. `off` removes the tool and excludes the addendum on subsequent runs. Rollback copies profile and addendum into a new revision while preserving the current mode. Revision 0 has empty content. `reset` clears only the addendum. Use `profile ""` to clear the owner profile. History shows up to 32 revisions per page. Use `history --before NUMBER` for older entries.

## Native clients

The Android client has been tested on an emulator. Physical phones and iOS runtime behavior remain unverified.

The [mobile library](../symbiote-mobile/src/lib.rs) uses the same [Rust session logic](../symbioted/src/client.rs) as the web client. The native shells provide HTTPS, credential storage, lifecycle events, file selection and rendering. They require a device-trusted HTTPS certificate, DNS and a private route to the gateway. They do not accept an insecure TLS option.

### Android

Build for ARM64 with Android SDK 35, NDK r27d, Java 21 and Gradle 8.14.3. Set `ANDROID_HOME` and `ANDROID_NDK_HOME` to your SDK and NDK directories. From the repository root run

```sh
rustup target add aarch64-linux-android
mobile/android/build-rust.sh
gradle -p mobile/android assembleDebug
adb install -r mobile/android/build/outputs/apk/debug/Symbiote-debug.apk
```

The [Android shell](../mobile/android/src/main/java/org/symbiote/mobile/MainActivity.java) targets API 35 with a minimum of 29. Rebuild Rust before packaging native changes. The debug APK is for testing. The app stores the client credential under a device-local Android Keystore key.

### iOS

Use Xcode with the iOS SDK, XcodeGen and an ARM64 target running iOS 17 or newer. On a Mac with Xcode selected, run

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
mobile/ios/check.sh
cd mobile/ios
xcodegen generate
open Symbiote.xcodeproj
```

The check links an unsigned device executable. The [project specification](../mobile/ios/project.yml) builds the matching Rust static library before the SwiftUI app. Choose a signing team and unique bundle identifier for a physical phone. Credentials use the unlocked, device-only Keychain class. The linked app and device lifecycle still need verification on iOS.

### Pair, resume and revoke

1. Enter the gateway's canonical HTTPS origin without a trailing slash and a segment. Choose **Pair** and confirm the code, device label and segment in the signed-in gateway browser within two minutes.
2. Choose an existing session. Create a session from a paired terminal first if the list is empty. Send a turn, leave the app and reopen it. Work stays on the gateway. The app replays authorized events, keeps a bounded transcript and requests a fresh review for any live action. It never queues decisions offline.
3. Check the account, target, model, arguments, diff and expiry. Choose **Approve once**, **Deny** or **Cancel run**. A worker's additional consent requirement still applies.
4. Use `symbioted shared clients "$G"` to find the installation. Run `symbioted shared revoke-client "$G" CLIENT_UUID`. Verify the device returns to pairing and another authorized client can still view the session. A revoked initiating client can cause dependent work to be cancelled.

## Offer one text file

Use the `phone-UUID` shown on the paired app. This is a distinct, short-lived worker identity bound to that installation. The administrator can grant the tool without making any file available.

```sh
P=phone-CLIENT_UUID
symbioted shared grant "$G" ari lab "$P" member,discover,phone-file
```

On the phone choose **Offer one text file**, confirm and select a UTF-8 document up to 8 KiB using the system picker. The app keeps a foreground snapshot. A second paired client for the same account and segment can fetch it once. No remote path, directory access, transcript entry or model call is involved.

```sh
symbiote shared --client "$C" --list
symbiote phone-file --client "$C" --worker "$P" --output ./selected.txt
symbioted shared revoke "$G" ari lab "$P" phone-file
```

The destination must be new. Android clears the offer on activity pause and iOS on leaving the active scene. Both drop pending decisions, discard late replies and attempt to disable the offer. The gateway expires a lost foreground lease after two seconds. Returning to the app requires a new selection. The file may already have been delivered if the transfer finished before revocation.

## Interactive Linux terminal

Use a supported [isolated Linux worker](../README.md#review-an-action). Set `"terminal": true` in its private `worker.json`. The worker probes the sandbox and shell before advertising the feature. Keep the gateway and worker under different OS accounts. The ordinary test runner and its approvals are independent.

```sh
symbioted shared grant "$G" ari lab alpha member,discover,read,terminal
symbiote terminal --client "$C" --worker alpha --seconds 120
```

Check the target and type `TERMINAL` in the paired client. Within 30 seconds, the worker owner runs `symbioted shared consent "$W"` on the worker, checks the request and types `TERMINAL`. An ordinary `YES` denies this request. The session expires at most 120 seconds after preview, including time spent waiting for consent.

This is a line-oriented interactive Dash shell. It supports shell builtins, Python 3, `ls`, `cat`, `head`, `wc`, `grep` and `sleep`. Full-screen programs and PTY job control are unavailable. It uses the filtered read-only workspace snapshot at `/src`, private temporary storage at `/build`, a clean environment, PID and network namespaces and the runner's resource limits. The client escapes terminal control characters. Input is limited to 2 KiB per line and 16 KiB total. Output is limited to 64 KiB. A session occupies the worker's single active job slot.

Type `/stop` to close the shell. On the worker, `touch "$W/terminal.stop"` stops execution and blocks new shells until the owner removes that file. To disable access for the account run `symbioted shared revoke "$G" ari lab alpha terminal`. Remove the worker policy setting to disable it for everyone. Loss of the paired client, gateway or worker connection ends the lease. Sessions cannot be reattached or replayed. The audit stores identifiers and outcome, excluding shell input and output.
