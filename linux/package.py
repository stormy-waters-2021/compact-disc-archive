"""Build and test a native x86-64 Linux development package."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile


ROOT = Path(__file__).resolve().parents[1]
TARGET = "x86_64-unknown-linux-gnu"
APP_NAME = "Compact Disc Archive"
COMMAND = "cda"


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def build_cli():
    # Keep source paths from the checkout and Cargo registry out of panic messages.
    cargo_home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")).resolve()
    paths = (Path.home(), cargo_home, ROOT)
    flags = os.environ.get("CARGO_ENCODED_RUSTFLAGS") or "\x1f".join(
        os.environ.get("RUSTFLAGS", "").split())
    remap = [f"--remap-path-prefix={path}=build" for path in paths]
    env = os.environ.copy()
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(filter(None, [flags, *remap]))
    subprocess.run(["cargo", "build", "--locked", "--release", "--bin", COMMAND,
                    "--target", TARGET], check=True, env=env)
    metadata = json.loads(output("cargo", "metadata", "--locked", "--format-version", "1",
                                 "--filter-platform", TARGET))
    binary = Path(metadata["target_directory"]) / TARGET / "release" / COMMAND
    data = binary.read_bytes()
    if any(os.fsencode(path) + b"/" in data for path in paths):
        raise RuntimeError("The executable contains a local build path")
    return binary, metadata["packages"]


def package_member(member):
    # A checkout on a Windows volume can mark every file executable.
    member.mode = 0o755 if member.isdir() or Path(member.name).name == COMMAND else 0o644
    member.uid = member.gid = 0
    member.uname = member.gname = ""
    return member


def collect_notices(packages, folder):
    shutil.copy("THIRD_PARTY_LICENSES.txt", folder)
    sysroot = Path(output("rustc", "--print", "sysroot"))
    library = sysroot / "share/doc/rust/COPYRIGHT-library.html"
    if library.exists():
        shutil.copy(library, folder)
    else:
        # Ubuntu packages Rust's library notices separately from rust-docs.
        version = ".".join(output("rustc", "-V").split()[1].split(".")[:2])
        copyright_file = Path(f"/usr/share/doc/libstd-rust-{version}-dev/copyright")
        shutil.copy(copyright_file, folder / "rust-standard-library.txt")

    with (folder / "rust-dependencies.txt").open("w", encoding="utf-8") as notices:
        for crate in packages:
            if not crate["source"]:
                continue
            source = Path(crate["manifest_path"]).parent
            files = sorted(p for p in source.iterdir() if p.is_file()
                           and p.name.upper().startswith(("LICENSE", "NOTICE", "COPYING")))
            if not files:
                raise RuntimeError(f"Missing license for {crate['name']}")
            if crate["name"] == "zstd-sys":
                files.append(source / "zstd/LICENSE")
            for path in files:
                print(crate["name"], crate["version"], path.relative_to(source), file=notices)
                print(path.read_text(encoding="utf-8"), file=notices)


def main():
    os.chdir(ROOT)
    if f"host: {TARGET}" not in output("rustc", "-vV"):
        raise SystemExit(f"Build on {TARGET}")
    binary, packages = build_cli()
    version = next(p["version"] for p in packages
                   if Path(p["manifest_path"]) == ROOT / "Cargo.toml")
    if output(binary, "--version") != f"{APP_NAME} {version}":
        raise RuntimeError("Unexpected application name or version")
    name = f"{APP_NAME.replace(' ', '-')}-{version}-linux-x86_64"
    destination = ROOT / "target/linux-dev"
    destination.mkdir(parents=True, exist_ok=True)

    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        stage = work / name
        stage.mkdir()
        shutil.copy(binary, stage)
        shutil.copy("LICENSE.txt", stage)
        shutil.copy("linux/README.txt", stage)
        (stage / "Licenses").mkdir()
        collect_notices(packages, stage / "Licenses")
        archive = work / f"{name}.tar.gz"
        with tarfile.open(archive, "w:gz") as package:
            package.add(stage, arcname=name, filter=package_member)
        with tarfile.open(archive) as package:
            package.extractall(work / "test", filter="data")
        unpacked = work / "test" / name
        for path in stage.rglob("*"):
            if path.is_file():
                copy = unpacked / path.relative_to(stage)
                original = binary if path == stage / COMMAND else path
                if not original.stat().st_size or copy.read_bytes() != original.read_bytes():
                    raise RuntimeError(f"Empty or mismatched package file: {copy}")
        subprocess.run(["bash", "linux/smoke.sh", unpacked / COMMAND], check=True)

        # Each build gets a new folder so earlier tested packages survive.
        run = Path(tempfile.mkdtemp(dir=destination))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        (run / "SHA256SUMS").write_text(f"{digest}  {archive.name}\n", encoding="ascii")
        shutil.copy(archive, run)
        print(run / archive.name)
        if "GITHUB_OUTPUT" in os.environ:
            with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as results:
                print(f"directory={run}", file=results)
                print(f"name={name}", file=results)


if __name__ == "__main__":
    main()
