"""Exercise host and controller signaling against a disposable loopback SnowRC server."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import secrets
import sqlite3
import subprocess
import tempfile
from urllib.error import HTTPError
from urllib.request import ProxyHandler, Request, build_opener


def check(server, folder, client_tests):
    db = folder / "devices.sqlite"
    env = {k: v for k, v in os.environ.items() if not k.startswith("SNOWRC_")}
    env.update(SNOWRC_DB=str(db), SNOWRC_LISTEN="127.0.0.1:0")
    password = secrets.token_urlsafe(24)
    digest = subprocess.check_output([server, "hash-admin-password", "--stdin"],
                                     input=password + "\n", text=True, env=env).strip()
    proc = subprocess.Popen([server], cwd=folder, env=env, stdout=subprocess.PIPE, text=True)
    try:
        address = proc.stdout.readline().strip().split()[-1]
        assert address.startswith("127.0.0.1:")
        opener = build_opener(ProxyHandler({}))

        def rpc(token, op, *, guest=False, **fields):
            path = "/v1/guest" if guest else "/v1/auth/client"
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = "Bearer " + token
            req = Request("http://" + address + path, headers=headers,
                          data=json.dumps(dict(op=op, **fields)).encode())
            with opener.open(req, timeout=8) as res:
                return json.load(res)

        email = "owner@example.test"
        with closing(sqlite3.connect(db)) as connection, connection:
            connection.execute("INSERT INTO accounts VALUES (?,?)", (email, digest))
        def login(name):
            return rpc(None, "login", email=email, password=password, name=name)
        host, controller, other = (login(name) for name in ("Host", "Viewer", "Viewer"))
        h, c = host["token"], controller["token"]
        def begin(camera, token=c):
            return rpc(token, "begin", target=host["device"], prefer_grant=True,
                       unattended=False, camera=camera)
        def end(s):
            rpc(h, "end", id=s["id"])
        def assert_attended(s):
            assert s["status"] == "pending" and not s["unattended"]
            end(s)
        def approved(camera):
            s = begin(camera)
            assert s["unattended"] and s["camera"] == camera and not s["invitation"]
            pending = rpc(h, "pending")
            assert any(p["id"] == s["id"] and p["unattended"] for p in pending)
            rpc(h, "decide", id=s["id"], accept=True)
            assert rpc(c, "session", id=s["id"])["status"] == "approved"
            return s

        rpc(h, "trust", device=controller["device"], enabled=True, camera=True)
        assert_attended(begin(False))
        assert_attended(begin(True))
        # The host's first desktop heartbeat can arrive after Begin. Only an
        # opted-in, already granted request for that same medium can be claimed.
        late = begin(False)
        assert not late["unattended"]
        rpc(h, "pending", ready="camera")
        assert not rpc(c, "session", id=late["id"])["unattended"]
        rpc(h, "pending", ready="desktop")
        assert rpc(c, "session", id=late["id"])["unattended"]
        end(late)
        rpc(h, "trust", device=controller["device"], enabled=False)
        rpc(h, "pending", ready="desktop")
        rpc(h, "pending", ready="camera")
        assert_attended(begin(False))
        rpc(h, "trust", device=controller["device"], enabled=True)  # v0.0.35
        end(approved(False))
        assert_attended(begin(True))
        assert rpc(h, "trust", device=controller["device"], enabled=True, camera=True)["camera"]
        assert_attended(begin(True, other["token"]))
        desktop, camera = approved(False), approved(True)
        rpc(h, "trust", device=controller["device"], enabled=True, camera=False)
        assert rpc(c, "session", id=camera["id"])["status"] == "closed"
        assert rpc(c, "session", id=desktop["id"])["status"] == "approved"
        assert_attended(begin(True))
        rpc(h, "trust", device=controller["device"], enabled=True, camera=True)
        camera = approved(True)
        rpc(h, "trust", device=controller["device"], enabled=False)
        for s in (desktop, camera):
            assert rpc(c, "session", id=s["id"])["status"] == "closed"
        assert_attended(begin(False))
        assert_attended(begin(True))
        rpc(h, "trust", device=controller["device"], enabled=True, camera=True)
        with closing(sqlite3.connect(db)) as connection:
            # The explicit grant is stored for this pair of devices.
            assert connection.execute("SELECT count(*) FROM camera_trust").fetchone()[0] == 1
        visitor = rpc(None, "guest", guest=True, name="Visitor")
        try:
            rpc(visitor["token"], "begin", guest=True, target=host["device"],
                unattended=False, camera=True, prefer_grant=True)
        except HTTPError as failure:
            assert failure.code == 403
        else:
            raise AssertionError("guest used a device grant")
        print("PASS: legacy desktop grant, explicit camera grant, parallel media, "
              "same-name device isolation, active-session revocation and guest isolation.")
        if client_tests:
            pair = json.dumps(dict(address=address, host=host, viewer=controller))
            for name, flags in [
                ("remote::tests::transfers_a_real_view_only_frame", ["--ignored"]),
                ("remote::camera_transport::tests::encrypted_camera_channel_transfers_native_size_without_input", []),
            ]:
                result = subprocess.run([client_tests, "--exact", name, "--nocapture", *flags],
                                        env=dict(env, SNOWRC_QA_PAIR=pair), capture_output=True, timeout=90)
                output = (result.stdout + result.stderr).decode("utf-8", errors="replace")
                print(output, flush=True)
                result.check_returncode()
                assert "1 passed" in output
    finally:
        proc.terminate()
        proc.wait(timeout=10)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("server", type=Path)
    parser.add_argument("--client-tests", type=Path, help="Windows Rust test binary for real WebRTC checks")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        check(str(args.server.resolve(strict=True)), Path(tmp), args.client_tests)
