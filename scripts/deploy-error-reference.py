from pathlib import Path
from datetime import datetime, timezone
import os, shutil, subprocess, tarfile
from urllib.request import urlopen

stage=Path(__file__).resolve().parent
if stage != Path("/root"): raise RuntimeError("Upload this script and errors-web.tar.gz to /root")
current=Path("/var/www/snowrc/current")
previous=current.resolve(strict=True)
if previous.parent != Path("/var/www/snowrc/releases"):
    raise RuntimeError("Unexpected website path")
stamp=datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
release=previous.parent/(stamp+"-errors")
snippet=Path("/etc/caddy/snowrc-site.routes.caddy")
original=snippet.read_bytes()
backup=stage/"routes.backup"
backup.write_bytes(original)
shutil.copytree(previous,release)
with tarfile.open(stage/"errors-web.tar.gz") as archive:
    if any(m.issym() or m.islnk() for m in archive.getmembers()):
        raise RuntimeError("Unexpected archive link")
    archive.extractall(release,filter="data")
for directory, _, files in os.walk(release):
    os.chmod(directory,0o755)
    for name in files: os.chmod(Path(directory)/name,0o644)
route=original.decode()
route=route.replace("@snowrc_website path / /index.html ", "@snowrc_website path / /errors /errors/ /errors.html /index.html ")
route=route.replace("    file_server", "    @snowrc_errors path /errors /errors/\n    rewrite @snowrc_errors /errors.html\n    file_server")
temporary=current.with_name("current.errors-"+stamp)
try:
    snippet.write_text(route)
    result=subprocess.run(["caddy","validate","--config","/etc/caddy/Caddyfile","--adapter","caddyfile"],capture_output=True)
    if result.returncode: raise RuntimeError("Caddy validation failed")
    temporary.symlink_to(release)
    os.replace(temporary,current)
    subprocess.run(["systemctl","reload","caddy"],check=True)
    with urlopen("https://rc.snoweven.com/errors.html",timeout=20) as response:
        if "VID-104" not in response.read().decode(): raise RuntimeError("Missing error catalog")
except BaseException:
    snippet.write_bytes(original)
    if current.resolve()!=previous:
        temporary.symlink_to(previous)
        os.replace(temporary,current)
    subprocess.run(["systemctl","reload","caddy"],check=True)
    raise
print("Error reference published",release)
