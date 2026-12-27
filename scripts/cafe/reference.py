"""Run the pinned Porpoise Café suite with ReWiind's Blood interpreter."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
SOURCE = Path(os.getenv("PORPOISE", ROOT.parent / "Porpoise")).resolve()
REV = "b4344458d91c836fde31f60924d27749e758623a"
OUT = ROOT / "target" / "cafe-reference"


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def replace(path, begin, end, replacement):
    text = path.read_text()
    start = text.index(begin)
    path.write_text(text[:start] + replacement + text[text.index(end, start):])


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    run(os.getenv("REWIIND_BLOOD", "blood"), "build", "cafe.abi", "--release",
        "--emit", "staticlib", "-o", OUT / "libcafe.a", cwd=ROOT / "blood")
    with tempfile.TemporaryDirectory(dir=OUT) as tmp:
        work = Path(tmp)
        with tempfile.TemporaryFile() as archive:
            run("git", "-C", SOURCE, "archive", REV, "Cargo.toml", "Cargo.lock",
                "crates/ppc", "crates/cafe", "crates/runtime/src/hw/external/ipl_glyphs.rs",
                "specs/10i-font-notice.txt", "specs/10e-cafe-exports.md", "specs/10c-cafe.md",
                stdout=archive)
            archive.seek(0)
            run("tar", "-xf", "-", cwd=work, stdin=archive)
        replace(work / "Cargo.toml", "members =", "\n", 'members = ["crates/cafe", "crates/ppc"]')
        src = work / "crates/cafe/src"
        env = {**os.environ, "CAFE_LIB": str(OUT), "CARGO_PROFILE_DEV_DEBUG": "0"}

        def driver(name):
            run("cargo", "build", "-p", "porpoise-cafe", "--bin", "runner",
                "--target-dir", OUT / "cargo", cwd=work, env=env)
            shutil.copy2(OUT / "cargo/debug/runner", OUT / name)

        (src / "bin").mkdir()
        shutil.copyfile(Path(__file__).with_name("runner.rs"), src / "bin/runner.rs")

        def suite():
            run("cargo", "test", "-p", "porpoise-cafe", "--lib", "--target-dir", OUT / "cargo",
                cwd=work, env=env)

        driver("original")
        suite()
        shutil.copyfile(Path(__file__).with_name("reference.rs"), src / "reference.rs")
        with (src / "lib.rs").open("a") as out:
            out.write("\n#[allow(unsafe_code)] mod reference;\n")
        replace(src / "core.rs", "self.cpu = Cpu {", "self.core_id =",
                "crate::reference::reset(&mut self.cpu, pc, lr, application);\n        ")
        replace(src / "core.rs", "let op = self.operation(core)?;", "\n    }",
                "crate::reference::step(core).map(|_| ())")
        replace(src / "process/observation.rs", "// Decode once", "self.events.push(event);",
                "let mut event = Event::before(core, false);\n        event.span = crate::reference::step(core)?;\n        ")
        replace(src / "loader/link/relocate.rs", "    let d = v.wrapping_sub(p);", "\n}",
                "    crate::reference::field(op, v, p)")
        replace(src / "loader/object.rs", "            drop(bytes);", "            object.declarations",
                "            object.info(id == program.program && !program.library)?;\n"
                "            crate::reference::object(&bytes, object.linked_entry, object.version, object.sections.len());\n"
                "            drop(bytes);\n")
        replace(src / "loader/archive.rs", "    Ok(block)\n}", "    Ok(block)\n}",
                "    crate::reference::frame(data, &block);\n")
        (src.parent / "build.rs").write_text(
            'fn main() { println!("cargo:rustc-link-search=native={}", std::env::var("CAFE_LIB").unwrap()); }')
        driver("hybrid")
        suite()


if __name__ == "__main__":
    main()
