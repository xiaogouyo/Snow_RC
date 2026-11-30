"""Atomically publish public static pages/downloads without restarting coordination."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import tarfile
import urllib.request
from datetime import datetime, timezone


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--staging", required=True, type=Path)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--setup-sha256", required=True)
    args = parser.parse_args()
    stage = args.staging.resolve()
    if stage.parent != Path("/root") or not stage.name.startswith("snowrc-deploy-"):
        raise RuntimeError("Unexpected staging directory")
    binary = stage / "SnowRC-windows-x64.exe"
    digest = hashlib.sha256(binary.read_bytes()).hexdigest()
    if digest != args.sha256 or binary.read_bytes()[:2] != b"MZ":
        raise RuntimeError("Client hash or executable format mismatch")
    setup = stage / "SnowRC-windows-x64-setup.exe"
    setup_digest = hashlib.sha256(setup.read_bytes()).hexdigest()
    if setup_digest != args.setup_sha256 or setup_digest == digest:
        raise RuntimeError("Installer does not match the release setup asset")
    base = Path("/var/www/snowrc/releases")
    current = base.parent / "current"
    if not current.is_symlink() or not current.resolve().is_relative_to(base):
        raise RuntimeError("Existing site is not a managed release")
    previous = current.resolve()
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    release = base / (stamp + "-static")
    release.mkdir(mode=0o755, exist_ok=False)
    with tarfile.open(stage / "snowrc-web.tar.gz") as archive:
        if any(member.issym() or member.islnk() for member in archive.getmembers()):
            raise RuntimeError("Static archive must not contain links")
        archive.extractall(release, filter="data")
    if not all((release / name).is_file() for name in ("index.html", "account.html", "privacy.html", "terms.html")):
        raise RuntimeError("Required static page missing")
    downloads = release / "downloads"
    downloads.mkdir()
    shutil.copy2(binary, downloads / "SnowRC-windows-x64.exe")
    shutil.copy2(setup, downloads / setup.name)
    sums = f"{digest}  {binary.name}\n{setup_digest}  {setup.name}\n"
    (downloads / "SHA256SUMS.txt").write_text(sums)
    for directory, _, files in os.walk(release):
        os.chmod(directory, 0o755)
        for name in files:
            os.chmod(Path(directory) / name, 0o644)
    temporary = current.with_name("current.new-" + stamp)
    temporary.symlink_to(release)
    os.replace(temporary, current)
    try:
        with urllib.request.urlopen("https://rc.snoweven.com/downloads/SHA256SUMS.txt", timeout=15) as response:
            if response.read(512).decode() != sums:
                raise RuntimeError("Published download checksum mismatch")
        with urllib.request.urlopen(f"https://rc.snoweven.com/downloads/{setup.name}", timeout=30) as response:
            if hashlib.file_digest(response, "sha256").hexdigest() != setup_digest:
                raise RuntimeError("Published installer differs from the release asset")
    except Exception:
        temporary.symlink_to(previous)
        os.replace(temporary, current)
        raise
    report = {"website": str(release), "previous": str(previous), "sha256": digest, "setup_sha256": setup_digest, "backend": "unchanged"}
    print(json.dumps(report))


if __name__ == "__main__":
    main()
