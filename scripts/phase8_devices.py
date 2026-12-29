"""Run one identical reviewed edit with one and three isolated Linux devices.

Host mode takes the split binary directory and combined symbioted path.
Only public certificates and one-use enrollment material cross devices.
"""
from contextlib import ExitStack
import importlib.util
import json
from pathlib import Path
import socket
import ssl
import subprocess
import sys
import uuid


def docker(*args, data=None):
    return subprocess.run(["docker", *args], input=data, stdout=subprocess.PIPE, text=True,
                          check=True, timeout=40).stdout.strip()


def rehearsal(split, combined, separate):
    with ExitStack() as cleanup:
        # No shared state directories, public ports, DNS routing or internet.
        prefix = f"100.110.{uuid.uuid4().int % 256}."
        ip = prefix + "2"
        network = docker("network", "create", "--internal", "--subnet", prefix + "0/29",
                         "symbiote-check-" + uuid.uuid4().hex)
        cleanup.callback(docker, "network", "rm", network)
        nodes = {}
        for i, role in enumerate(["agent", "provider", "worker"] if separate else ["agent"]):
            daemon = split / ("symbioted" if role == "agent" else role) if separate else combined
            mounts = ["-v", f"{daemon}:/bin-test/symbioted:ro"]
            if role == "agent":
                mounts.extend(["-v", f"{split}/symbiote:/bin-test/symbiote:ro"])
            node = docker("run", "-d", "--pull", "never", "--init", "--network", network, "--ip", prefix + str(i + 2),
                          "--cap-drop", "ALL", "-e", "PYTHONDONTWRITEBYTECODE=1",
                          "-v", f"{Path(__file__).resolve().parent}:/checks:ro", *mounts,
                          "symbiote-shared-check", "sleep", "240")
            cleanup.callback(docker, "rm", "-f", node)
            nodes[role] = node

        def run(role, *cmd, data=None, background=False):
            uid = dict(agent=1001, provider=1002, worker=1000)[role]
            return docker("exec", "-d" if background else "-i", "--user", f"{uid}:{uid}",
                          nodes.get(role, nodes["agent"]), *cmd, data=data)

        def write(role, path, value):
            data = value if isinstance(value, str) else json.dumps(value)
            run(role, "sh", "-ec", 'umask 077; cat > "$1"', "write", path, data=data)

        def shared(role, cmd, *args, **kwargs):
            return run(role, "/bin-test/symbioted", "shared", cmd, "/tmp/" + role, *args, **kwargs)

        issuer = shared("agent", "identity", ip)
        cert = run("agent", "cat", "/tmp/agent/identity.pem")
        run("agent", "/bin-test/symbioted", "shared", "identity", "/tmp/tls", "symbiote.test")
        for ext in ("key", "pem"):
            run("agent", "cp", "/tmp/tls/identity." + ext, "/tmp/agent/https." + ext)
        write("agent", "/tmp/agent/gateway.json", dict(ip=ip, origin="https://symbiote.test:8443",
                                                       workers_port=9443))
        invitation = shared("agent", "bootstrap", "ari")
        shared("agent", "serve", background=True)
        check = ["python3", "/checks/phase8_devices.py", "--agent", ip]
        run("agent", *check, "pair", data=invitation)
        account = shared("agent", "account-id", "ari")
        for role in ("worker", "provider"):
            pin = (shared(role, "identity", "desk") if role == "worker"
                   else shared(role, "provider-identity"))
            public = run(role, "cat", f"/tmp/{role}/identity.pem")
            write("agent", "/tmp/peer.pem", public)
            ticket = shared("agent", "enroll" if role == "worker" else "enroll-provider",
                            "desk", "/tmp/peer.pem", pin)
            write(role, f"/tmp/{role}/gateway.pem", cert)
            write(role, f"/tmp/{role}/invite", ticket)
            if role == "worker":
                run(role, "mkdir", "-m", "700", "/tmp/src")
                write(role, "/tmp/src/example", "original\n")
                write(role, "/tmp/worker/worker.json", dict(worker="desk", workspace="/tmp/src",
                      patch=True, fingerprint=issuer, gateway=ip + ":9443"))
                shared("agent", "grant", "ari", "lab", "desk",
                       "member,discover,read,history,output,approve,patch,model-desk/chat")
                shared(role, "connect", background=True)
                run("agent", *check, "worker")
        shared("agent", "grant-provider", "desk", "ari")
        run("provider", "/bin-test/symbioted", "shared", "identity", "/tmp/vendor", "127.0.0.1")
        run("provider", "sh", "-ec", "umask 077; exec python3 /checks/phase7_vendor.py /tmp/vendor "
            ">/tmp/vendor/log", background=True)
        write("provider", "/tmp/provider/profiles.json", dict(chat=dict(
            endpoint="https://127.0.0.1:8444/v1", destination="local", features=["patch", "usage"],
            ca_file="/tmp/vendor/identity.pem", secret_file="/tmp/vendor/synthetic.key",
            context_tokens=4096, outbound="workspace", model="rehearsal")))
        write("provider", "/tmp/provider/provider.json", dict(
            provider="desk", enabled=True, gateway=ip + ":9443",
            profiles=dict(chat=dict(owner=account, billing_owner="ari")),
            grants=[dict(issuer=issuer, account=account, profiles=dict(chat=["lab"]))]))
        shared("provider", "connect-provider", background=True)
        run("agent", *check, "edit")
        for role in ("agent", "worker"):
            run(role, "test", "!", "-r", "/tmp/vendor/synthetic.key")
        assert run("worker", "cat", "/tmp/src/example") == "changed"
        assert shared("agent", "outcomes").count("desk applied") == 1
        assert run("provider", "cat", "/tmp/vendor/log").splitlines()[1:] == [
            "Authenticated request 1 patch proposal", "Authenticated request 2 applied result"]
        print("PASS ", "three containers" if separate else "one container",
              "two authenticated calls, one reviewed edit, one outcome, zero calls on replay", flush=True)


def agent(ip, action):
    from check_phase8 import cli, terminal
    spec = importlib.util.spec_from_file_location("fixture", Path(__file__).with_name("check-shared.py"))
    t = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(t)
    t.procs, t.https, t.IP = [], 8443, ip
    t.ORIGIN = "https://symbiote.test:8443"
    pem = Path("/tmp/agent/https.pem")
    t.context = ssl.create_default_context(cafile=str(pem))
    client = Path("/tmp/client.json")
    if action == "pair":
        def up():
            try:
                with socket.create_connection((ip, t.https), .5):
                    return True
            except OSError:
                return False
        t.until(up)
        cookie = t.login("ari", t.Authenticator(), sys.stdin.read())
        t.private(client, dict(origin=t.ORIGIN, ip=ip, ca=pem.read_text(), token=t.pair(cookie)["token"]))
        return
    who = json.loads(client.read_text())
    if action == "worker":
        t.until(lambda: t.online(who, "desk"))
        assert t.discover(who)["providers"] == []
        t.chat(who, "desk", "desk/chat", 403)
        return
    t.until(lambda: "desk/chat" in t.discover(who)["workers"][0]["profiles"])
    hosts = ["/bin-test/symbiote", "hosts", "--store", "/tmp/hosts"]
    cli(hosts + ["add", "primary", "--client", client])
    cli(hosts + ["prefer", "primary", "--provider", "desk/chat"])
    shared = ["/bin-test/symbiote", "shared", "--store", "/tmp/hosts"]
    terminal(t, shared + ["--new", "--worker", "desk"], t.ORIGIN, "chatviadesk")
    item, = t.http("/v1/sessions", who=who)["sessions"]
    session = item["session"]
    t.submit(who, session, "Replace original with changed once in example.")
    proposal = t.collect(who, session, stop="approval")[-1]
    assert proposal["action"] == dict(tool="patch", path="example", before="original", after="changed")
    t.decide(who, proposal)
    finish = t.collect(who, session)[-1]["kind"]
    assert finish["reason"] == "complete" and finish["usage"]["model_calls"] == 2
    terminal(t, shared + ["--session", session], session, "Done", "chatviadesk")


if __name__ == "__main__":
    if sys.argv[1] == "--agent":
        agent(*sys.argv[2:])
    else:
        for separate in (False, True):
            rehearsal(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve(), separate)
