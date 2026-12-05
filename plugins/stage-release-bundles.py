"""Verify this run's guest artifacts before desktop Rust embeds them."""

from hashlib import sha256
from pathlib import Path
import sys
from zipfile import ZipFile

COMPONENT_HEADER = bytes.fromhex("0061736d0d000100")
COMPONENT_LIMIT = 16 * 1024 * 1024
MANIFEST_LIMIT = 64 * 1024


def checked_payload(source: Path, folder: Path) -> bytes:
    name = f"YinQiDao-{folder.name}-plugin.zip"
    archive_path = source / name
    if not 0 < archive_path.stat().st_size <= COMPONENT_LIMIT + MANIFEST_LIMIT:
        raise ValueError(f"Invalid archive size: {name}")
    expected_file = source / f"{name}.sha256"
    if not 0 < expected_file.stat().st_size <= 256:
        raise ValueError(f"Invalid checksum file size: {name}")
    expected, listed_name = expected_file.read_text(encoding="ascii").strip().split("  ")
    if listed_name != name or sha256(archive_path.read_bytes()).hexdigest() != expected:
        raise ValueError(f"Artifact checksum mismatch: {name}")
    with ZipFile(archive_path) as archive:
        if sorted(archive.namelist()) != ["plugin.toml", "provider.wasm"]:
            raise ValueError(f"Unexpected files: {name}")
        if not 0 < archive.getinfo("plugin.toml").file_size <= MANIFEST_LIMIT:
            raise ValueError(f"Invalid manifest size: {name}")
        if not 0 < archive.getinfo("provider.wasm").file_size <= COMPONENT_LIMIT:
            raise ValueError(f"Invalid component size: {name}")
        manifest = archive.read("plugin.toml")
        # The packaged manifest must come from the desktop commit. Normalize desktop checkout
        # CRLF (Windows autocrlf) versus the Linux artifact checkout before comparison.
        checkout = (folder / "plugin.toml").read_bytes().replace(b"\r\n", b"\n")
        if manifest.replace(b"\r\n", b"\n") != checkout:
            raise ValueError(f"Manifest differs from desktop source checkout: {name}")
        payload = archive.read("provider.wasm")
        if not payload.startswith(COMPONENT_HEADER):
            raise ValueError(f"Not a WASM component: {name}")
        return payload


def main() -> None:
    source = Path(sys.argv[1])
    here = Path(__file__).resolve().parent
    folders = [here / name for name in ("netease", "qqmusic")]
    # Validate both bundles before writing either. Only fixed checkout destinations are written.
    payloads = [checked_payload(source, folder) for folder in folders]
    for folder, payload in zip(folders, payloads, strict=True):
        (folder / "provider.wasm").write_bytes(payload)
        print(f"Staged {folder.name}: {len(payload)} bytes")


if __name__ == "__main__":
    main()
