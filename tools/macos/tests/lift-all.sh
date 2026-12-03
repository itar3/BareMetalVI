#!/bin/bash
# Exercise cache invalidation and seed routing without title data or a compiler.
set -euo pipefail
script=${1:-$(cd "$(dirname "$0")/.." && pwd -P)/lift-all.sh}
tmp=$(mktemp -d "${TMPDIR:-/tmp}/lift-test.XXXXXX")
tmp=$(cd "$tmp" && pwd -P)
trap 'rm -rf "$tmp"' EXIT
repo="$tmp/repo"
dump="$tmp/input files"
lift="$tmp/lift files"
export fixture="$tmp" PATH="$tmp/bin:$PATH"
mkdir -p "$repo/tools/macos" "$repo/crates/baremetal-recomp/src" "$dump" "$tmp/bin" "$tmp/target/release/examples"
cp "$script" "$repo/tools/macos/lift-all.sh"
touch "$repo/crates/baremetal-recomp/src/"{rt_host.c,rt_unit.c}
touch "$dump"/sample.exe "$dump"/helper.dll

cat > "$tmp/bin/rustup" <<'FIXTURE'
#!/bin/bash
printf '%s\n' "$fixture"
FIXTURE
cat > "$tmp/bin/cargo" <<'FIXTURE'
#!/bin/bash
if [[ $1 == metadata ]]; then printf '{"target_directory":"%s/target"}\n' "$fixture"; fi
FIXTURE
cat > "$tmp/target/release/examples/lift_input" <<'FIXTURE'
#!/bin/bash
# The patch bakes the output size into the executable, as the real one does.
{ cat "$1"; printf 'output %s\n' "$BAREMETAL_OUTPUT"; } > "$2"
: > "$2.known"
FIXTURE
cat > "$tmp/target/release/baremetal-recomp" <<'FIXTURE'
#!/bin/bash
set -eu
header="$3/rt.h"
cmp -s "$fixture/header" "$header" || cp "$fixture/header" "$header"
for file in tu_00000.c table.c rt_unit.c; do
  [[ -f "$3/$file" ]] || touch "$3/$file"
done
if [[ ! -s "$3/tu_00000.c" ]]; then printf 'void f_1000(Cpu *c) {}\n' > "$3/tu_00000.c"; fi
if [[ ! -s "$3/tu_00001.c" ]]; then printf 'void f_2000(Cpu *c) {}\n' > "$3/tu_00001.c"; fi
if [[ "${5:-}" == *.txt ]]; then cat "$5" > "$fixture/$(basename "$3").seeds"; fi
printf '%s\n' "$*" >> "$fixture/recomp.log"
FIXTURE
cat > "$tmp/bin/clang" <<'FIXTURE'
#!/bin/bash
set -eu
if [[ $1 == --version ]]; then echo "fixture clang"; exit; fi
if [[ $1 == -\#\#\# ]]; then
  printf ' "clang" "-target-cpu" "%s" "-x" "c"\n' "${fixture_cpu:-apple-m4}" >&2
  exit
fi
printf '%s\n' "$*" >> "$fixture/clang.log"
for arg in "$@"; do
  [[ "$arg" != */obsolete.o ]] || exit 9
  if [[ ${output:-} == next ]]; then printf 'dylib or object\n' > "$arg"; exit; fi
  if [[ "$arg" == -o ]]; then output=next; fi
done
exit 1
FIXTURE
chmod +x "$tmp/bin/"* "$tmp/target/release/baremetal-recomp" "$tmp/target/release/examples/lift_input"
printf 'initial header\n' > "$tmp/header"

run_lift() {
  "$repo/tools/macos/lift-all.sh" "$dump" "$lift" 1 > "$tmp/output" 2>&1 ||
    { cat "$tmp/output" >&2; return 1; }
}

# Reject an output inside the read-only input before making directories.
if "$repo/tools/macos/lift-all.sh" "$dump" "$dump/lift" 1 >/dev/null 2>&1; then
  echo 'lift output inside the input was accepted' >&2
  exit 1
fi
[[ ! -e "$dump/lift" ]]

run_lift
rm "$tmp/clang.log"
run_lift
grep -qF 'lift is current' "$tmp/output"
[[ ! -f "$tmp/clang.log" ]]

# Only the relevant unit gets a seed. Do not link abandoned objects.
touch "$lift/sample/obsolete.o"
printf '%s\n' 'sample 0x128 caller helper+0x12' 'sample 0x128 caller sample+0x30' > "$lift/runtime-seeds.txt"
sleep 1
printf 'updated header\n' > "$tmp/header"
printf '# translator update\n' >> "$tmp/target/release/baremetal-recomp"
run_lift
[[ $(cat "$tmp/sample.seeds") == 0x128 && ! -s "$tmp/helper.seeds" ]]
grep -F -- "-c $lift/sample/tu_00000.c" "$tmp/clang.log" >/dev/null

rm "$tmp/clang.log" "$lift/sample/libsample.dylib"
run_lift
[[ -s "$lift/sample/libsample.dylib" ]]

# Fail the fixture when a negative cache assertion does not hold.
refute() { if "$@"; then echo "unexpected: $*" >&2; exit 1; fi; }

cp "$lift/.inputs" "$tmp/default.inputs"
cp "$lift/.compiler" "$tmp/default.compiler"
rm "$tmp/clang.log"
BAREMETAL_LIFT_HOST_CPU=1 run_lift
grep -F -- '-mcpu=apple-m4' "$tmp/clang.log" >/dev/null
refute cmp -s "$tmp/default.inputs" "$lift/.inputs"
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
rm "$tmp/clang.log"
BAREMETAL_LIFT_HOST_CPU=1 run_lift
grep -qF 'lift is current' "$tmp/output"
[[ ! -e "$tmp/clang.log" ]]

fixture_cpu=unknown BAREMETAL_LIFT_HOST_CPU=1 run_lift
grep -qF 'clang did not resolve the host CPU' "$tmp/output"
grep -F -- '-mcpu=apple-m1' "$tmp/clang.log" >/dev/null
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
BAREMETAL_LIFT_HOST_CPU=0 run_lift
cmp -s "$tmp/default.inputs" "$lift/.inputs"
cmp -s "$tmp/default.compiler" "$lift/.compiler"

# BAREMETAL_LIFT_FPCR_AH: its defines reach every compile and the compiler key; a bad value is refused.
rm -f "$tmp/clang.log"
if [[ $(sysctl -n hw.optional.arm.FEAT_AFP 2>/dev/null) == 1 ]]; then
  BAREMETAL_LIFT_FPCR_AH=check run_lift
  grep -F -- '-DRT_FPCR_AH -DRT_FPCR_AH_CHECK' "$tmp/clang.log" >/dev/null
  refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
else
  BAREMETAL_LIFT_FPCR_AH=1 run_lift
  grep -qF 'no FEAT_AFP' "$tmp/output"
fi
if BAREMETAL_LIFT_FPCR_AH=yes run_lift; then echo "unexpected: a bad BAREMETAL_LIFT_FPCR_AH was accepted" >&2; exit 1; fi
BAREMETAL_LIFT_FPCR_AH=off run_lift
cmp -s "$tmp/default.compiler" "$lift/.compiler"

# BAREMETAL_LIFT_NEON_HELPERS is on by default (-DRT_NEON_HELPERS); =1 matches the default and =0 compiles without it under its own key.
rm -f "$tmp/clang.log"
BAREMETAL_LIFT_NEON_HELPERS=1 run_lift
grep -qF 'lift is current' "$tmp/output"
[[ ! -e "$tmp/clang.log" ]]
BAREMETAL_LIFT_NEON_HELPERS=0 run_lift
refute grep -qF -- '-DRT_NEON_HELPERS' "$tmp/clang.log"
refute cmp -s "$tmp/default.inputs" "$lift/.inputs"
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
rm "$tmp/clang.log"
BAREMETAL_LIFT_NEON_HELPERS=0 run_lift
grep -qF 'lift is current' "$tmp/output"
[[ ! -e "$tmp/clang.log" ]]
BAREMETAL_LIFT_NEON_HELPERS=1 run_lift
grep -F -- '-DRT_NEON_HELPERS' "$tmp/clang.log" >/dev/null
cmp -s "$tmp/default.inputs" "$lift/.inputs"
cmp -s "$tmp/default.compiler" "$lift/.compiler"
# BAREMETAL_LIFT_ABI_SPILL: a separate compiler key (the recompiler reads the switch itself); a bad value is refused.
BAREMETAL_LIFT_ABI_SPILL=1 run_lift
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
if BAREMETAL_LIFT_ABI_SPILL=yes run_lift; then echo "unexpected: a bad BAREMETAL_LIFT_ABI_SPILL was accepted" >&2; exit 1; fi
BAREMETAL_LIFT_ABI_SPILL=0 run_lift
cmp -s "$tmp/default.compiler" "$lift/.compiler"
# BAREMETAL_LIFT_TSO=strict: -DRT_TSO_ALL instead of -DRT_TSO, its own compiler key; a bad value is refused.
rm -f "$tmp/clang.log"
BAREMETAL_LIFT_TSO=strict run_lift
grep -F -- '-DRT_TSO_ALL' "$tmp/clang.log" >/dev/null
refute grep -F -- '-DRT_TSO ' "$tmp/clang.log"
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
cp "$lift/.compiler" "$tmp/strict.compiler"
if BAREMETAL_LIFT_TSO=loose run_lift; then echo "unexpected: a bad BAREMETAL_LIFT_TSO was accepted" >&2; exit 1; fi
# BAREMETAL_LIFT_TSO=relaxed: the default's -DRT_TSO, but its own compiler key (the recompiler reads the switch).
rm -f "$tmp/clang.log"
BAREMETAL_LIFT_TSO=relaxed run_lift
grep -F -- '-DRT_TSO ' "$tmp/clang.log" >/dev/null
refute grep -F -- '-DRT_TSO_ALL' "$tmp/clang.log"
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
refute cmp -s "$tmp/strict.compiler" "$lift/.compiler"
BAREMETAL_LIFT_TSO=default run_lift
cmp -s "$tmp/default.compiler" "$lift/.compiler"
# BAREMETAL_LIFT_WRITE_SPILL: 1 and check are two more compiler keys; a bad value is refused.
BAREMETAL_LIFT_WRITE_SPILL=1 run_lift
refute cmp -s "$tmp/default.compiler" "$lift/.compiler"
cp "$lift/.compiler" "$tmp/write-spill.compiler"
BAREMETAL_LIFT_WRITE_SPILL=check run_lift
refute cmp -s "$tmp/write-spill.compiler" "$lift/.compiler"
if BAREMETAL_LIFT_WRITE_SPILL=yes run_lift; then echo "unexpected: a bad BAREMETAL_LIFT_WRITE_SPILL was accepted" >&2; exit 1; fi
BAREMETAL_LIFT_WRITE_SPILL=0 run_lift
cmp -s "$tmp/default.compiler" "$lift/.compiler"

# Store mode (#816): the lift is keyed by its inputs, not by the checkout or lift path.
store="$tmp/lift store"
links="$tmp/links"
run_store() { # <repo> <link>
  BMVI_LIFT_PRUNE_GRACE=${BMVI_LIFT_PRUNE_GRACE:-0} "$1/tools/macos/lift-all.sh" "$dump" --store "$store" --link "$2" 1 > "$tmp/output" 2>&1 ||
    { cat "$tmp/output" >&2; return 1; }
}
lifts() { find "$store" -mindepth 1 -maxdepth 1 -type d ! -name '.*' | sort; }
compiles() { [[ -f "$tmp/clang.log" ]] || { echo 0; return; }; grep -c -- ' -c ' "$tmp/clang.log" || true; }

# Usage and path checks: a store inside the input is refused before anything is made.
if "$repo/tools/macos/lift-all.sh" "$dump" --store "$store" 1 >/dev/null 2>&1; then
  echo '--store without --link was accepted' >&2; exit 1
fi
if "$repo/tools/macos/lift-all.sh" "$dump" --store "$dump/store" --link "$links/x" 1 >/dev/null 2>&1; then
  echo 'a store inside the input was accepted' >&2; exit 1
fi
[[ ! -e "$dump/store" ]]

# A real lift folder at the link moves into the store as a legacy clone source, not under a key:
# its stamp is the path-bearing one of the plain mode.
mkdir -p "$links"
mv "$lift" "$links/legacy checkout"
rm -f "$tmp/clang.log"
run_store "$repo" "$links/legacy checkout"
[[ -L "$links/legacy checkout" ]]
first=$(readlink "$links/legacy checkout")
key=$(basename "$first")
[[ $key =~ ^[0-9a-f]{16}$ && $(cat "$first/.key") == "$key" ]]
ls -d "$store"/legacy-* >/dev/null
grep -qF 'cloned from legacy-' "$tmp/output"
# The clone keeps file times, so no unit recompiles.
[[ $(compiles) == 0 && -s "$first/sample/libsample.dylib" ]]

# Another checkout of the same sources, at another path and with its own recompiler binary,
# reuses that lift without lifting.
cp -R "$repo" "$tmp/repo two"
printf '# rebuilt in another checkout\n' >> "$tmp/target/release/baremetal-recomp"
rm -f "$tmp/clang.log"
run_store "$tmp/repo two" "$links/two"
grep -qF 'lift is current' "$tmp/output"
[[ $(readlink "$links/two") == "$first" && ! -f "$tmp/clang.log" ]]

# Runtime seeds change the stamp, not the key: the same folder lifts again.
printf '%s\n' 'sample 0x200 caller sample+0x40' >> "$first/runtime-seeds.txt"
run_store "$tmp/repo two" "$links/two"
refute grep -qF 'lift is current' "$tmp/output"
[[ $(readlink "$links/two") == "$first" && $(cat "$tmp/sample.seeds") == *0x200* ]]

# A recompiler source change is a new key, cloned from the most recent lift.
printf '/* changed */\n' >> "$tmp/repo two/crates/baremetal-recomp/src/rt_unit.c"
run_store "$tmp/repo two" "$links/two"
second=$(readlink "$links/two")
[[ $second != "$first" && $(readlink "$links/legacy checkout") == "$first" ]]
grep -qF "cloned from $key" "$tmp/output"

# The patched executable is part of the key: another baked output size is another lift.
BAREMETAL_OUTPUT=1920x1080 run_store "$repo" "$links/legacy checkout"
third=$(readlink "$links/legacy checkout")
[[ $third != "$first" && $third != "$second" ]]

# Four lifts: the store keeps the 3 most recently used. The oldest is the legacy folder.
[[ $(lifts | wc -l) -eq 3 ]]
refute ls -d "$store"/legacy-* >/dev/null 2>&1

# A lift that a run holds is never removed, even when it is the oldest.
/usr/bin/lockf -k "$first/.lock" sleep 6 &
holder=$!
sleep 1
BAREMETAL_OUTPUT=2560x1440 run_store "$repo" "$links/legacy checkout"
[[ -d "$first" && $(lifts | wc -l) -eq 4 ]]
wait "$holder"
# Once it is free, the next store run removes it.
BAREMETAL_OUTPUT=2560x1440 run_store "$repo" "$links/legacy checkout"
grep -qF 'lift is current' "$tmp/output"
[[ ! -e "$first" && $(lifts | wc -l) -eq 3 ]]

# hold <folder>...: stands for runs lifting into those folders, until release.
hold() {
  : > "$tmp/hold"
  rm -f "$tmp/held"
  local command=(sh -c 'touch "$1/held"; while [ -e "$1/hold" ]; do sleep 0.1; done' sh "$tmp")
  for folder in "$@"; do command=(/usr/bin/lockf -k "$folder/.lock" "${command[@]}"); done
  "${command[@]}" &
  holder=$!
  while [[ ! -e "$tmp/held" ]]; do sleep 0.1; done
}
release() { rm -f "$tmp/hold"; wait "$holder"; }

# A new key never clones a lift that a run is lifting (it may hold half-written units): it takes the
# next most recent one instead.
fourth=$(readlink "$links/legacy checkout")
hold "$fourth"
BAREMETAL_OUTPUT=3840x2160 run_store "$repo" "$links/legacy checkout"
release
fifth=$(readlink "$links/legacy checkout")
[[ $fifth != "$fourth" && $fifth != "$third" ]]
grep -qF "skipped $(basename "$fourth") as a clone source" "$tmp/output"
grep -qF "cloned from $(basename "$third")" "$tmp/output"

# When every lift is being lifted, the new one starts empty and lifts everything.
hold "$fifth" "$fourth" "$third"
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 run_store "$repo" "$links/legacy checkout"
release
[[ $(grep -c 'as a clone source: it is being lifted' "$tmp/output") -eq 3 ]]
grep -qE '^new lift [0-9a-f]{16}, empty$' "$tmp/output"
sixth=$(readlink "$links/legacy checkout")
[[ $(compiles) -gt 0 && -s "$sixth/sample/libsample.dylib" ]]
# The selected compiler CPU also separates store directories.
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_HOST_CPU=1 run_store "$repo" "$links/host cpu"
tuned=$(readlink "$links/host cpu")
[[ $tuned != "$sixth" ]]
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_HOST_CPU=1 run_store "$repo" "$links/host cpu reuse"
[[ $(readlink "$links/host cpu reuse") == "$tuned" && ! -e "$tmp/clang.log" ]]

# L7: fixed image base applies to the main exe units only (not DLLs, rt_unit.c or librt) and keys the store.
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_FIXED_BASE=1 run_store "$repo" "$links/fixed"
fixed_lift=$(readlink "$links/fixed")
[[ $fixed_lift != "$sixth" ]]
grep -E -- "-DRT_FIXED_BASE.*-c .*/sample/tu_00000\.c" "$tmp/clang.log" >/dev/null
grep -E -- "-DRT_FIXED_BASE.*-c .*/sample/table\.c" "$tmp/clang.log" >/dev/null
refute grep -E -- "-DRT_FIXED_BASE.*rt_unit\.c" "$tmp/clang.log"
refute grep -E -- "-DRT_FIXED_BASE.*helper/" "$tmp/clang.log"
refute grep -E -- "-DRT_FIXED_BASE.*rt_host\.c" "$tmp/clang.log"
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_FIXED_BASE=1 run_store "$repo" "$links/fixed reuse"
[[ $(readlink "$links/fixed reuse") == "$fixed_lift" && ! -f "$tmp/clang.log" ]]

# L7: PGO generate and PGO use (keyed by content hash, not path; spaces allowed; missing file refused).
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_PGO=generate run_store "$repo" "$links/pgo gen"
pgo_gen=$(readlink "$links/pgo gen")
[[ $pgo_gen != "$sixth" && $pgo_gen != "$fixed_lift" ]]
grep -F -- "-fprofile-instr-generate" "$tmp/clang.log" >/dev/null
grep -E -- "-dynamiclib.*-fprofile-instr-generate" "$tmp/clang.log" >/dev/null
refute env BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_PGO="$tmp/no such.profdata" "$repo/tools/macos/lift-all.sh" "$dump" --store "$store" --link "$links/bad pgo" 1 >/dev/null 2>&1
mkdir -p "$tmp/pgo dir a" "$tmp/pgo dir b"
printf 'profdata v1\n' > "$tmp/pgo dir a/run.profdata"
cp "$tmp/pgo dir a/run.profdata" "$tmp/pgo dir b/copy.profdata"
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_PGO="$tmp/pgo dir a/run.profdata" run_store "$repo" "$links/pgo use a"
pgo_use_a=$(readlink "$links/pgo use a")
[[ $pgo_use_a != "$pgo_gen" ]]
grep -F -- "-fprofile-instr-use=$tmp/pgo dir a/run.profdata" "$tmp/clang.log" >/dev/null
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_PGO="$tmp/pgo dir b/copy.profdata" run_store "$repo" "$links/pgo use b"
[[ $(readlink "$links/pgo use b") == "$pgo_use_a" && ! -f "$tmp/clang.log" ]]
printf 'profdata v2\n' > "$tmp/pgo dir b/copy.profdata"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_PGO="$tmp/pgo dir b/copy.profdata" run_store "$repo" "$links/pgo use b"
[[ $(readlink "$links/pgo use b") != "$pgo_use_a" ]]

# L7: order file passes -Wl,-order_file, drops -disable-machine-sink on hot units only, and keys by content.
printf '_f_1000\n' > "$tmp/pgo dir a/hot order.txt"
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_ORDER_FILE="$tmp/pgo dir a/hot order.txt" run_store "$repo" "$links/order"
order_lift=$(readlink "$links/order")
[[ $order_lift != "$sixth" ]]
grep -F -- "-Wl,-order_file,$tmp/pgo dir a/hot order.txt" "$tmp/clang.log" >/dev/null
refute grep -E -- "-disable-machine-sink.*-c .*/sample/tu_00000\.c" "$tmp/clang.log"
grep -E -- "-disable-machine-sink.*-c .*/sample/tu_00001\.c" "$tmp/clang.log" >/dev/null
refute env BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_ORDER_FILE="$tmp/no such.order" "$repo/tools/macos/lift-all.sh" "$dump" --store "$store" --link "$links/bad order" 1 >/dev/null 2>&1

# A lift used within the grace period is not pruned, even beyond the 3 kept (#852): the selecting
# checkout has touched it but not yet taken its lock. These checks use [ ], not [[ ]]: macOS's bash 3.2
# does not stop a set -e script on a failed [[ ]].
count() { lifts | wc -l | tr -d ' '; }
before=$(count)
BMVI_LIFT_PRUNE_GRACE=3600 BAREMETAL_OUTPUT=7680x4320 run_store "$repo" "$links/legacy checkout"
[ "$(count)" -eq $((before + 1)) ]
BMVI_LIFT_PRUNE_GRACE=3600 BAREMETAL_OUTPUT=7680x4321 run_store "$repo" "$links/legacy checkout"
[ "$(count)" -eq $((before + 2)) ]
# With no grace the next run prunes back to the 3 most recently used.
BAREMETAL_OUTPUT=7680x4322 run_store "$repo" "$links/legacy checkout"
[ "$(count)" -eq 3 ]

# L2: BAREMETAL_LIFT_HOST_LIB passes --host-lib to baremetal-recomp and separates store keys.
rm -f "$tmp/recomp.log" "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_HOST_LIB=1 run_store "$repo" "$links/hl on"
hl_on=$(readlink "$links/hl on")
[[ $hl_on != "$sixth" ]]
grep -F -- "--host-lib on" "$tmp/recomp.log" >/dev/null
rm -f "$tmp/recomp.log" "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_HOST_LIB=check run_store "$repo" "$links/hl check"
hl_check=$(readlink "$links/hl check")
[[ $hl_check != "$hl_on" && $hl_check != "$sixth" ]]
grep -F -- "--host-lib check" "$tmp/recomp.log" >/dev/null
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_HOST_LIB=1 run_store "$repo" "$links/hl on reuse"
[[ $(readlink "$links/hl on reuse") == "$hl_on" && ! -f "$tmp/clang.log" ]]
refute env BAREMETAL_OUTPUT=5120x2880 BAREMETAL_LIFT_HOST_LIB=bogus "$repo/tools/macos/lift-all.sh" "$dump" --store "$store" --link "$links/hl bad" 1 >/dev/null 2>&1

# BAREMETAL_LIFT_NEON_HELPERS is on by default in store mode; =1 shares the default key and =0 gets its own.
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=6400x3600 run_store "$repo" "$links/neon default"
neon_default=$(readlink "$links/neon default")
grep -F -- '-DRT_NEON_HELPERS' "$tmp/clang.log" >/dev/null
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=6400x3600 BAREMETAL_LIFT_NEON_HELPERS=1 run_store "$repo" "$links/neon on"
[[ $(readlink "$links/neon on") == "$neon_default" && ! -f "$tmp/clang.log" ]]
rm -f "$tmp/clang.log"
BAREMETAL_OUTPUT=6400x3600 BAREMETAL_LIFT_NEON_HELPERS=0 run_store "$repo" "$links/neon off"
neon_off=$(readlink "$links/neon off")
[[ $neon_off != "$neon_default" ]]
refute grep -qF -- '-DRT_NEON_HELPERS' "$tmp/clang.log"

echo 'lift-all fixture passed'
