#!/bin/sh
# What to run after every change of blood/: the checker, the lints, the parts that also run in a browser, built for
# WebAssembly, and rewiind with and without its screens, to look at the entries that compiled code calls. `blood check` alone does not see code
# that the browser's target refuses. WITHOUT_SCREENS=1 leaves out the program with the screens, where what they need is missing.
# Arguments go to each command, as --db FOLDER. BLOOD_CC is a clang that knows WebAssembly, which Apple's does not.
set -eu
cd "$(dirname "$0")/../../blood"
python3 ../scripts/version.py
if [ -z "${BLOOD_CC:-}" ] && [ -x /opt/homebrew/opt/llvm/bin/clang ]; then BLOOD_CC=/opt/homebrew/opt/llvm/bin/clang; export BLOOD_CC; fi
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
blood "$@" check --all-errors > "$out/check" 2>&1 || { cat "$out/check"; exit 1; }
cat "$out/check"
# With another checkout's store, Blood looks at that checkout and only warns.
if grep -q "belongs to workspace" "$out/check"; then echo "blood-check: the store is another checkout's" >&2; exit 1; fi
blood "$@" lint --all-errors
for name in webgpu_worker.abi web_audio web_screens.main; do
    blood "$@" build "$name" --target wasm32-unknown-unknown --emit cdylib -o "$out/$name.wasm"
done
# The library that reads discs is not built here, so nothing is linked for the browser's program.
cat > "$out/no-linker" <<'LINKER'
#!/bin/sh
while [ $# -gt 1 ]; do [ "$1" = -o ] && printf '\0asm\1\0\0\0' > "$2"; shift; done
LINKER
chmod +x "$out/no-linker"
BLOOD_WASM_LD="$out/no-linker" blood "$@" build web.abi --target wasm32-unknown-unknown --emit cdylib -o "$out/web.wasm"
# A computer without what the screens need has to be able to build rewiind_plain. One that has it all would not notice.
python3 - <<'PLAIN'
import pathlib, re, sys
seen, left = set(), ["rewiind_plain"]
while left:
    name = left.pop()
    if name not in seen:
        seen.add(name)
        text = pathlib.Path("pkg", name, "package.blood")
        if text.exists(): left += re.findall(r'Dep \{ name: "([^"]+)"', text.read_text())
if bad := seen & {"ui", "letters", "screens"}: sys.exit(f"rewiind_plain must not depend on {', '.join(sorted(bad))}")
PLAIN
# The entries without Blood's guard must not reach a trap, which only the built program shows. The system's own clang compiles its C,
# on Linux through blood-clang, without which Blood cannot compile the C of `ui`.
if [ "$(uname)" = Linux ]; then BLOOD_CC=$PWD/../scripts/blood/blood-clang; export BLOOD_CC; else unset BLOOD_CC; fi
for name in rewiind_plain rewiind; do
    if [ "$name" = rewiind ] && [ "${WITHOUT_SCREENS:-}" = 1 ]; then echo "blood-check: rewiind with its screens left out"; continue; fi
    blood "$@" build "$name.main.main" --release --lto thin --symbols -o "$out/$name"
    python3 ../scripts/blood/bare-exports.py "$out/$name"
done
echo "blood-check: ok"
