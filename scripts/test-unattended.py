"""Windows headless-process QA against loopback signalling; no sensors or input.

Uses a disposable LOCALAPPDATA for child processes. Never edits the user's
startup entries, login, or unattended setting. Run with a normal Windows user
token so Windows DPAPI is available.
"""
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def launch(executable, appdata, argument="--snowrc-unattended-agent"):
    environment = dict(os.environ, LOCALAPPDATA=str(appdata))
    return subprocess.Popen(
        [str(executable), argument], env=environment,
        creationflags=subprocess.CREATE_NO_WINDOW,
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    )


if len(sys.argv) > 1 and sys.argv[1] == "--launch":
    print(launch(Path(sys.argv[2]), Path(sys.argv[3])).pid, flush=True)
    sys.exit(0)


class Blob(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("data", ctypes.POINTER(ctypes.c_ubyte))]


def encrypt(value):
    payload = json.dumps(value).encode("utf-8")
    source = (ctypes.c_ubyte * len(payload)).from_buffer_copy(payload)
    source_blob = Blob(len(payload), source)
    output = Blob()
    protect = ctypes.WinDLL("crypt32", use_last_error=True).CryptProtectData
    protect.argtypes = [ctypes.POINTER(Blob), wintypes.LPCWSTR, ctypes.POINTER(Blob),
                        ctypes.c_void_p, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(Blob)]
    protect.restype = wintypes.BOOL
    if not protect(ctypes.byref(source_blob), None, None, None, None, 1, ctypes.byref(output)):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        return ctypes.string_at(output.data, output.size)
    finally:
        free = ctypes.WinDLL("kernel32").LocalFree
        free.argtypes = [ctypes.c_void_p]
        free(ctypes.cast(output.data, ctypes.c_void_p))


def wait_until(predicate, description, seconds=15):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(.05)
    raise AssertionError("Timed out: " + description)


def process_running(pid):
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
    kernel.OpenProcess.restype = wintypes.HANDLE
    kernel.WaitForSingleObject.argtypes = [wintypes.HANDLE, wintypes.DWORD]
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    handle = kernel.OpenProcess(0x00100000, False, pid)
    if not handle:
        return False
    try:
        return kernel.WaitForSingleObject(handle, 0) == 0x102
    finally:
        kernel.CloseHandle(handle)


def main():
    repo = Path(__file__).resolve().parent.parent
    exe = Path(sys.argv[1] if len(sys.argv) > 1 else repo / "target/release/snowrc.exe").resolve()
    binary = exe.read_bytes()
    pe = struct.unpack_from("<I", binary, 0x3c)[0]
    assert struct.unpack_from("<H", binary, pe + 24 + 68)[0] == 2, "release must use the Windows GUI subsystem (no console at logon)"
    root = repo / "target" / ("unattended-qa-" + uuid.uuid4().hex)
    folder = root / "appdata" / "Snow_RC"
    folder.mkdir(parents=True)
    counts = {"polls": 0, "decisions": [], "ends": 0}
    guard = threading.Lock()

    def session(id="desktop", unattended=True, camera=False):
        return dict(id=id, caller="trusted", target="host", unattended=unattended,
                    camera=camera, status="pending", offer=None, answer=None)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            assert self.path == "/v1/auth/client"
            assert self.headers.get("Authorization") == "Bearer qa-loopback-only-token"
            request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            code = 200
            body = {}
            with guard:
                op = request["op"]
                if op == "devices":
                    counts["polls"] += 1
                    if counts["polls"] == 1:
                        code, body = 503, {"error": "temporary test outage"}
                    else:
                        body = []
                elif op == "pending":
                    body = [session("attended", False), session("camera", True, True), session()]
                elif op == "session":
                    body = session()
                elif op == "decide":
                    assert request["accept"] is True
                    counts["decisions"].append(request["id"])
                elif op == "ice":
                    body = []
                elif op == "end":
                    counts["ends"] += 1
                else:
                    code = 400
            payload = json.dumps(body).encode()
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    profile = dict(origin=f"http://127.0.0.1:{server.server_port}", email="qa@example.test",
                   credentials=dict(device="host", token="qa-loopback-only-token"), access_code=None)
    config = dict(generation="process-qa", executable="\\\\?\\" + str(exe), profile=profile)
    permission = encrypt(config)
    (folder / "unattended.dpapi").write_bytes(permission)
    (folder / "desktop-device.dpapi").write_bytes(encrypt(profile))
    child = None
    agent_pid = None
    try:
        # The launcher exits immediately. Its child must keep signalling alive.
        parent = subprocess.run([sys.executable, str(Path(__file__).resolve()), "--launch", str(exe), str(folder.parent)], capture_output=True, text=True, check=True)
        agent_pid = int(parent.stdout.strip())
        wait_until(lambda: counts["decisions"] == ["desktop"], "headless auto-approval after network retry")
        assert process_running(agent_pid), "host must survive the launcher's exit"
        polls = counts["polls"]
        wait_until(lambda: counts["polls"] > polls, "polling after launcher exit")
        duplicate = launch(exe, folder.parent)
        assert duplicate.wait(timeout=5) == 0
        assert process_running(agent_pid), "duplicate launch must not replace the first host"
        (folder / "unattended.dpapi").unlink()
        wait_until(lambda: not process_running(agent_pid), "permission revocation stops the process", 10)
        assert counts["ends"] == 1

        # A normal user logon recovers from a previous update's pause marker.
        (folder / "unattended.dpapi").write_bytes(permission)
        (folder / "unattended.pause").write_text("pause", encoding="ascii")
        child = launch(exe, folder.parent, "--snowrc-autostart-agent")
        wait_until(lambda: len(counts["decisions"]) == 2, "autostart recovery")
        assert not (folder / "unattended.pause").exists()
        (folder / "desktop-device.dpapi").unlink()
        assert child.wait(timeout=10) == 0, "deleting login credentials must stop the host"
        assert counts["decisions"] == ["desktop", "desktop"], "camera and attended requests must not be approved"
        assert counts["ends"] == 2
        result = dict(result="PASS", checks=["GUI-subsystem/no-console", "launcher-exit survival", "network retry", "single host instance", "desktop-only auto-approval", "revocation closes session", "autostart pause recovery", "credential removal stops host"], **counts)
        (root / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        print(json.dumps(result, ensure_ascii=False))
        print("Report: " + str(root / "result.json"))
    finally:
        (folder / "unattended.dpapi").unlink(missing_ok=True)
        if child is not None:
            try:
                child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                child.terminate()
                child.wait(timeout=5)
        if agent_pid is not None:
            wait_until(lambda: not process_running(agent_pid), "test process cleanup", 10)
        server.shutdown()
        # Remove only the disposable, known QA profile files (never user state).
        for name in ["desktop-device.dpapi", "unattended-state.json", "unattended.pause", "unattended.lock"]:
            (folder / name).unlink(missing_ok=True)


if __name__ == "__main__":
    main()
