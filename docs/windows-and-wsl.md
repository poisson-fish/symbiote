# Windows and WSL 2 workers

Use a native Windows worker to read files and inspect the host. Use a separate WSL 2 worker to run isolated Linux tests. The Windows binaries have been cross-compiled. Native installation, access controls and WSL networking have yet to be verified on physical devices.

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

Place the enrollment files and `worker.json` in that directory, inheriting its owner-only permissions. Use UTF-8 without a byte order mark. Choose an absolute, separate workspace such as `C:\SymbioteFixture` with a harmless marker. JSON paths require doubled backslashes. Set `patch` and `test` to false. Only list, search, read and explicitly granted inspection are supported. Junctions, other reparse points, alternate streams, short-name aliases and multiply linked files are rejected. Start `symbioted.exe shared connect $State`. With `independent` enabled, each Windows workspace read waits for `symbioted.exe shared consent $State` over an owner-only local named pipe. Confirm that a different account cannot approve. Try a veto and a fresh read with local approval.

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
