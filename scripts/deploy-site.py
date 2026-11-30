"""Run on the SnowRC server after compiling and uploading the staging bundle.

Never exports server credentials. Backs up configuration and the SQLite DB locally,
validates Caddy before restarting, and restores the previous binary/config on failure.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shlex
import shutil
import sqlite3
import subprocess
import tarfile
import time
import urllib.request
from datetime import datetime, timezone


def command(*args):
    result = subprocess.run(args, capture_output=True, text=True)
    if result.returncode:
        raise RuntimeError(f"Command failed: {args[0]} (exit {result.returncode})")
    return result.stdout.strip()


def atomic_copy(source, target):
    temporary = target.with_name(target.name + ".deploy-new")
    shutil.copy2(source, temporary)
    os.chmod(temporary, 0o755)
    os.replace(temporary, target)


def set_env(contents, key, value):
    line = key + "=" + value
    pattern = re.compile(r"^" + re.escape(key) + r"=.*$", re.MULTILINE)
    return pattern.sub(line, contents) if pattern.search(contents) else contents.rstrip() + "\n" + line + "\n"


def health():
    for _ in range(20):
        try:
            with urllib.request.urlopen("http://127.0.0.1:8380/health", timeout=2) as response:
                data = json.loads(response.read(1024))
            if data.get("service") == "snowrc-coordination" and data.get("status") == "ok":
                return
        except (OSError, ValueError):
            pass
        time.sleep(0.5)
    raise RuntimeError("New coordination service did not become healthy")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--staging", required=True, type=Path)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--setup-sha256", required=True)
    args = parser.parse_args()
    stage, binary = args.staging.resolve(), args.binary.resolve()
    if not str(stage).startswith("/root/snowrc-deploy-"):
        raise RuntimeError("Unexpected staging directory")
    if binary.read_bytes()[:4] != b"\x7fELF":
        raise RuntimeError("Expected a Linux ELF executable")
    setup = stage / "SnowRC-windows-x64-setup.exe"
    setup_digest = hashlib.sha256(setup.read_bytes()).hexdigest()
    if setup_digest != args.setup_sha256:
        raise RuntimeError("Installer does not match the release setup asset")
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    backup = Path("/opt/snowrc/backups") / ("website-" + stamp)
    backup.mkdir(parents=True, mode=0o700, exist_ok=False)
    os.chmod(backup.parent, 0o700)
    caddy = Path("/etc/caddy/Caddyfile")
    snippet = Path("/etc/caddy/snowrc-site.routes.caddy")
    env = Path("/etc/snowrc/server.env")
    executable = Path("/opt/snowrc/snowrc-server")
    current = Path("/var/www/snowrc/current")
    release = Path("/var/www/snowrc/releases") / stamp
    originals = [caddy, env, executable]
    if snippet.exists():
        originals.append(snippet)
    for path in originals:
        shutil.copy2(path, backup / path.name)
    previous_site = os.readlink(current) if current.is_symlink() else None
    if current.exists() and not current.is_symlink():
        raise RuntimeError("Existing website directory is not a managed symlink")
    settings = {}
    for line in env.read_text().splitlines():
        if "=" in line and not line.lstrip().startswith("#"):
            key, value = line.split("=", 1)
            if key in {"SNOWRC_DB", "SNOWRC_LISTEN"}:
                parts = shlex.split(value)
                settings[key] = parts[0] if parts else ""
    listen = settings.get("SNOWRC_LISTEN", "127.0.0.1:8380")
    if listen not in {"127.0.0.1:8380", "[::1]:8380"}:
        raise RuntimeError("Only a private loopback backend is supported")
    database = Path(settings.get("SNOWRC_DB", "snowrc.sqlite3"))
    if not database.is_absolute():
        pid = command("systemctl", "show", "snowrc", "-p", "MainPID", "--value")
        database = Path(os.readlink("/proc/" + pid + "/cwd")) / database
    with sqlite3.connect("file:" + str(database) + "?mode=ro", uri=True) as source:
        with sqlite3.connect(backup / "database.sqlite3") as destination:
            source.backup(destination)
    os.chmod(backup / "database.sqlite3", 0o600)
    with sqlite3.connect(backup / "database.sqlite3") as db:
        account_count = db.execute("SELECT COUNT(*) FROM accounts WHERE email NOT LIKE 'guest:%'").fetchone()[0]
    release.mkdir(parents=True, exist_ok=False)
    os.chmod(release.parent, 0o755)
    os.chmod(release.parent.parent, 0o755)
    with tarfile.open(stage / "snowrc-web.tar.gz") as archive:
        archive.extractall(release, filter="data")
    downloads = release / "downloads"
    downloads.mkdir(exist_ok=True)
    shutil.copy2(stage / "SnowRC-windows-x64.exe", downloads / "SnowRC-windows-x64.exe")
    digest = hashlib.sha256((downloads / "SnowRC-windows-x64.exe").read_bytes()).hexdigest()
    if setup_digest == digest:
        raise RuntimeError("Installer and portable downloads must be distinct files")
    shutil.copy2(setup, downloads / setup.name)
    (downloads / "SHA256SUMS.txt").write_text(f"{digest}  SnowRC-windows-x64.exe\n{setup_digest}  {setup.name}\n")
    for root, dirs, files in os.walk(release):
        os.chmod(root, 0o755)
        for name in files:
            os.chmod(Path(root) / name, 0o644)
    changed = False
    try:
        original = caddy.read_text()
        marker = "import /etc/caddy/snowrc-site.routes.caddy"
        if marker not in original:
            pattern = re.compile(r"^(\s*(?:https://)?rc\.snoweven\.com\s*\{)[ \t]*$", re.MULTILINE)
            updated, count = pattern.subn(lambda m: m.group(0) + "\n\t" + marker, original)
            if count != 1:
                raise RuntimeError("Could not identify the existing SnowRC site block")
        else:
            updated = original
        changed = True
        shutil.copy2(stage / "snowrc-site.routes.caddy", snippet)
        os.chmod(snippet, 0o644)
        caddy.write_text(updated)
        validation = subprocess.run(["caddy", "validate", "--config", str(caddy), "--adapter", "caddyfile"], capture_output=True, text=True)
        (backup / "caddy-validation.log").write_text(validation.stdout + validation.stderr)
        if validation.returncode:
            raise RuntimeError("Caddy validation failed; private log retained with backup")
        contents = set_env(env.read_text(), "SNOWRC_PUBLIC_ORIGIN", "https://rc.snoweven.com")
        contents = set_env(contents, "SNOWRC_TRUST_LOCAL_PROXY", "1")
        env.write_text(contents)
        os.chmod(env, 0o600)
        atomic_copy(binary, executable)
        command("systemctl", "restart", "snowrc")
        health()
        temporary = current.with_name("current.new-" + stamp)
        temporary.symlink_to(release)
        os.replace(temporary, current)
        command("systemctl", "reload", "caddy")
        if command("systemctl", "is-active", "snowrc") != "active" or command("systemctl", "is-active", "caddy") != "active":
            raise RuntimeError("A deployment service is not active")
        with sqlite3.connect("file:" + str(database) + "?mode=ro", uri=True) as db:
            if db.execute("SELECT COUNT(*) FROM accounts WHERE email NOT LIKE 'guest:%'").fetchone()[0] != account_count:
                raise RuntimeError("Account count changed unexpectedly during migration")
        report = {"backup": str(backup), "website": str(release), "download_sha256": digest, "accounts_preserved": account_count, "backend": "healthy"}
        (backup / "report.json").write_text(json.dumps(report, indent=2))
        print(json.dumps(report))
    except Exception:
        if changed:
            for path in originals:
                if path == executable:
                    atomic_copy(backup / path.name, path)
                else:
                    shutil.copy2(backup / path.name, path)
            if previous_site is not None:
                temporary = current.with_name("current.rollback")
                temporary.symlink_to(previous_site)
                os.replace(temporary, current)
            subprocess.run(["systemctl", "restart", "snowrc"], capture_output=True)
            subprocess.run(["systemctl", "reload", "caddy"], capture_output=True)
            print("Deployment rolled back; private backups retained:", backup)
        raise


if __name__ == "__main__":
    main()
