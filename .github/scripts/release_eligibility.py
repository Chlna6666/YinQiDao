"""Gate weekly builds against the last successfully published code snapshot."""
import fnmatch
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import tomllib
from urllib.request import Request, urlopen

NIGHTLY = re.compile(r"nightly-[0-9a-f]{7,40}\Z")
STABLE = re.compile(r"v[0-9]+\.[0-9]+\.[0-9]+\Z")
TEXT_ONLY = {".md", ".rst", ".txt", ".adoc", ".ftl"}
INPUT_TREES = ("src/", "crates/", "assets/", "plugins/", "vendor/", "packaging/", "patches/")
BOOTSTRAP_BASELINE = "c0be967b9b43c4c4681de22292d12945e28eb263"


def is_build_input(path):
    p = PurePosixPath(path)
    if "docs" in p.parts or p.suffix.lower() in TEXT_ONLY:
        return False
    if path in {"Cargo.toml", "Cargo.lock", "build.rs", ".github/workflows/desktop-release.yml"}:
        return True
    if fnmatch.fnmatchcase(path, ".cargo/*") or path.startswith(".github/scripts/release_"):
        return True
    return path.startswith(INPUT_TREES)


def request_releases(repository, token):
    root = os.environ.get("GITHUB_API_URL", "https://api.github.com")
    headers = {"Accept": "application/vnd.github+json", "Authorization": f"Bearer {token}"}
    for page in range(1, 101):
        request = Request(f"{root}/repos/{repository}/releases?per_page=100&page={page}", headers=headers)
        with urlopen(request, timeout=20) as response:
            entries = json.load(response)
        yield from entries
        if len(entries) < 100:
            return
    raise RuntimeError("Release inventory exceeded pagination limit")


def published_baseline(releases):
    candidates = [
        release
        for release in releases
        if not release["draft"]
        and release["published_at"]
        and (NIGHTLY.fullmatch(release["tag_name"]) if release["prerelease"]
             else STABLE.fullmatch(release["tag_name"]))
    ]
    if not candidates:
        return BOOTSTRAP_BASELINE
    tag = max(candidates, key=lambda release: release["published_at"])["tag_name"]
    return subprocess.check_output(["git", "rev-parse", f"refs/tags/{tag}^{{commit}}"], text=True).strip()


def main():
    event = os.environ["GITHUB_EVENT_NAME"]
    ref = os.environ["GITHUB_REF"]
    if event == "push" and ref.startswith("refs/tags/v"):
        tag = ref.removeprefix("refs/tags/")
        version = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
        if not STABLE.fullmatch(tag) or tag != f"v{version}":
            raise SystemExit("Stable tag must match the Cargo package version")
        if not Path("packaging/android/build.ps1").is_file() or not Path("crates/yinqidao-android-host/Cargo.toml").is_file() or not Path("packaging/android/release-certificate.sha256").is_file():
            raise SystemExit("These tagged sources do not include Android packaging; refusing a partial release")
        result = {"build": "true", "channel": "stable"}
    elif event in {"schedule", "workflow_dispatch"} and ref == "refs/heads/main":
        old = published_baseline(request_releases(os.environ["GITHUB_REPOSITORY"], os.environ["GH_TOKEN"]))
        now = os.environ["GITHUB_SHA"]
        raw = subprocess.check_output(["git", "diff", "--name-only", "--no-renames", "-z", old, now, "--"])
        changed = [os.fsdecode(item) for item in raw.split(b"\0") if item]
        inputs = sum(is_build_input(path) for path in changed)
        print(f"Published baseline {old[:8]}: {inputs} build inputs changed out of {len(changed)} paths.")
        result = {"build": str(inputs > 0).lower(), "channel": "weekly"}
    else:
        result = {"build": "false", "channel": "none"}
    with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as output:
        for key, value in result.items():
            print(f"{key}={value}", file=output)


if __name__ == "__main__":
    main()
