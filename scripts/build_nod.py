"""Build the disc adapter without putting the builder's home directory in Rust panic messages."""

import os
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def build_nod(*options, root=ROOT, lock="--locked"):
    env = os.environ.copy()
    flags = env.get("CARGO_ENCODED_RUSTFLAGS")
    args = flags.split("\x1f") if flags else env.get("RUSTFLAGS", "").split()
    # Rust uses the last matching prefix. Keep paths inside the source tree relative.
    home = Path.home()
    cargo = Path(env.get("CARGO_HOME", home / ".cargo")).resolve()
    for directory, label in ((home, "home"), (cargo, "cargo"), (root, ".")):
        args.append(f"--remap-path-prefix={directory}={label}")
    env["CARGO_ENCODED_RUSTFLAGS"] = "\x1f".join(args)
    subprocess.run(["cargo", "build", lock, "--release", "-p", "rewiind-nod-ffi", *options],
                   cwd=root, env=env, check=True)


if __name__ == "__main__":
    build_nod(*sys.argv[1:])
