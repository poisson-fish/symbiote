"""Send a single synthetic text-only turn through a configured gateway."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import uuid


def check(binary, profiles, name):
    with tempfile.TemporaryDirectory() as tmp:
        source = Path(tmp) / "empty"
        source.mkdir()
        with subprocess.Popen(
            [binary, "gateway", source, Path(tmp) / "state",
             "--provider", name, "--profiles", profiles],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        ) as proc:
            def send(**body):
                print(json.dumps(dict(version=1, body=body)), file=proc.stdin, flush=True)

            def receive():
                return json.loads(proc.stdout.readline())["body"]

            send(op="open", session="new", after=0)
            session = receive()["session"]
            label = receive()["label"]
            if not label.endswith(" / prompt only"):
                raise ValueError("live check requires a prompt_only profile")
            print(label)
            assert receive()["type"] == "ready"
            send(op="submit", session=session, request=str(uuid.uuid4()),
                 text="Reply with only the word GREEN.")
            text = ""
            while True:
                reply = receive()
                assert reply["type"] == "event", reply["type"]
                event = reply["kind"]
                if event["type"] == "delta":
                    text += event["text"]
                elif event["type"] == "finished":
                    print(event["reason"], event["usage"])
                    assert event["reason"] == "complete"
                    assert event["usage"]["model_calls"] == 1
                    assert "green" in text.lower()
                    break
                else:
                    assert event["type"] in ("user", "notice")
            proc.stdin.close()
            assert proc.wait(timeout=5) == 0


if __name__ == "__main__":
    check(*sys.argv[1:])
