# Windows and WSL 2

## Host a native gateway

The Windows x64 gateway runs in PowerShell without WSL. This preview has been cross-compiled. Verify it on Windows with disposable state before relying on it. The signed alpha.1 Windows packages predate the gateway. With a full build that includes `symbioted.exe`, start in the extracted program folder and skip the build steps.

To build from this checkout, use Rust 1.93 or later with the x64 MSVC toolchain and Visual Studio C++ build tools, plus Node.js 24 and npm. From the repository root run the following commands.

```powershell
rustup target add wasm32-unknown-unknown
npm --prefix web ci
npm --prefix web run build
cargo build --locked --release -p symbioted --no-default-features --features gateway
Set-Location .\target\release
```

Choose a [connection mode](gateway.md#choose-a-connection). Use an ordinary Windows account, a fixed local NTFS drive and an existing trusted parent outside all worker projects. Let setup create the state directory with its owner-only access control list.

```powershell
.\symbioted.exe shared setup-gateway "$HOME\.symbiote-gateway"
```

Open the one-use link on this machine. Choose from local, LAN, Nexus relay and Tailscale modes. For Nexus, register each device from setup. For Tailscale only, create the trusted HTTPS chain `https.pem` and private key `https.key` inside the new directory. If using Tailscale certificates, run the command shown in setup from that directory in a second PowerShell window. New files should inherit access for your account alone. Moving a file from another directory can preserve its old permissions. Keep API key files private too.

Continue with [guided setup](gateway.md#guided-setup) to choose the model, pair a worker, grant access and [connect your Nexus account](gateway.md#chat-in-nexus) or register a local passkey. For later starts run the command below or [install a logon task](operations.md#build-and-install).

```powershell
.\symbioted.exe shared serve "$HOME\.symbiote-gateway"
```

Nexus relay starts automatically with its saved settings. For an older self-hosted private relay append `--relay "$HOME\.symbiote-gateway\link"`. Windows supports the gateway side of relay connections. The terminal's local `relay-client` socket and the separate outbound provider role require Unix. The preview worker supports both PowerShell and a disposable sandbox.

## Use the terminal locally

With the full preview bundle, open PowerShell in the extracted folder. Use a local project on a fixed drive and keep it separate from state. The first command prints a system report. The second opens the standalone terminal with the offline model.

```powershell
.\symbiote.exe info --workspace C:\Projects\example --section system
.\symbiote.exe local --workspace C:\Projects\example --provider mock
```

The terminal connects to its own child process through anonymous pipes. Standalone Windows workspace tools allow reads and inspection. For agent commands, use an enrolled worker.

## Choose a worker

With the preview bundle use your normal Windows account and a separate worker state folder.

```powershell
.\symbiote-worker.exe shared setup-worker "$HOME\.symbiote-worker"
```

To build the worker separately, run `cargo build --locked --release -p symbioted --no-default-features --features remote-worker` from source. Copy its `target\release\symbioted.exe` to `symbiote-worker.exe` before building the gateway into the same directory.

For [agent commands](gateway.md#agent-commands), choose **Full host** and **Ask every time** on the worker and gateway and enable host commands on the model profile. Ask the agent to run `Get-Location` in Windows PowerShell. Check the exact script before approving it. PowerShell runs without a profile or interactive input and has the worker account’s permissions. The gateway, worker and their credentials can live under your usual account. Full host commands can read or change that account’s Symbiote files.

Choose **Sandbox** on both sides for disposable Linux shell commands. This needs Docker with Linux containers and the local Debian image. The Linux paired interactive terminal and isolated Python test runner remain separate features. A WSL 2 worker is optional for those workflows.

The Windows binaries have been cross-compiled. Native installation, access controls and WSL networking have yet to be verified on physical devices.

## Enroll two workers

Use disposable credentials, state and workspaces for the examples. Run the commands from the root of a source checkout in each environment.

1. Set up the [private gateway](gateway.md#prepare-the-private-network) on a separate host. Use the Windows host's Tailscale connection for both workers. Check the outbound route from each environment to the worker port. Neither worker needs an inbound listener.
2. Build `symbioted` separately in Windows and the WSL 2 distro. Use a fresh name and local state directory in each environment. Follow [enrollment](gateway.md#enroll-a-worker) twice, transferring only public certificates and the individual one-use invitations. Verify distinct fingerprints. Do not copy the identity key, journal or root between the two workers.
3. On Windows run the native tests, then generate the identity from an ordinary account. Use a fixed local drive and an existing trusted parent for the new, owner-only state directory.

```powershell
cargo test --locked -p symbioted --no-default-features --features remote-worker
cargo build --locked --release -p symbioted --no-default-features --features remote-worker
$State = Join-Path $env:LOCALAPPDATA 'SymbioteWinFixture'
.\target\release\symbioted.exe shared identity $State win-fixture
```

Place the enrollment files and `worker.json` in that directory, inheriting its owner-only permissions. Use UTF-8 without a byte order mark. Choose an absolute, separate workspace such as `C:\SymbioteFixture` with a harmless marker. JSON paths require doubled backslashes. Set `patch` and `test` to false. Leave `execution` disabled for the read-only fixture. In the file tools, junctions, other reparse points, alternate streams, short-name aliases and multiply linked files are rejected. Start `symbioted.exe shared connect $State`. With `independent` enabled, each Windows workspace read waits for `symbioted.exe shared consent $State` over an owner-only local named pipe. Confirm that a different account cannot approve. Try a veto and a fresh read with local approval.

4. Use a dedicated WSL 2 distro with the [Linux runner prerequisites](../README.md#review-an-action). Keep state and workspace on the distro's ext4 volume. Disable Windows executable interop and Windows PATH injection in this fixture distro. The runner requires a readable `/proc/sys/fs/binfmt_misc/status` with either global registration disabled or every registered handler disabled. It stays hidden if it cannot verify this. Keep the Windows control workspace outside the source tree. From the repository root in WSL, prepare the following fixture.

```sh
umask 077
cargo build --locked --release -p symbioted --no-default-features --features remote-worker
W="$HOME/.symbiote-wsl-fixture"
./target/release/symbioted shared identity "$W" wsl-fixture
mkdir "$HOME/wsl-fixture"
cp scripts/phase4_fixture.py "$HOME/wsl-fixture/test_example.py"
ln -s /mnt/c/SymbioteFixture "$HOME/wsl-fixture/windows"
```

Set the absolute path to that workspace in the WSL policy and enable only `test` in addition to reads. Complete the invitation exchange and run `./target/release/symbioted shared connect "$W"`. Check the control marker in Windows and its absence in the sandbox. The fixture must report `isolated-ok` and exit successfully.

## Browser checks

On Linux, install the WebAssembly target and build the gateway, TUI and workers. Docker needs to allow nested user namespaces. The image build downloads browser dependencies. The test runs without external networking, with a dummy interface for the private address and a temporary Chromium trust store.

```sh
rustup target add wasm32-unknown-unknown
npm --prefix web ci
npm --prefix web run build
cargo build --locked --workspace --features symbioted/remote-provider
scripts/check-web.sh
```

The [browser test](../scripts/check_web.py) checks sign-in, approval, cancellation, expiry and reconnection using Chromium and WebKit. It uses a Linux worker and a virtual passkey. Check installation, lock and unlock on your own phones separately.
