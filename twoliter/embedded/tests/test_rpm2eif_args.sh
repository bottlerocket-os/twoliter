#!/usr/bin/env bash
#
# Test the argument-validation half of `rpm2eif`: check that the EIF flag
# allowlist rejects incompatible feature combinations with clear errors,
# that `--os-image-size-gib` is validated as an integer, and that the
# legal-flag path proceeds past validation (fails later on the missing
# RPM directory, which is the point at which we stop caring).
#
# Complements:
#   - `test_partyplanner.sh`: layout math (`set_eif_partition_sizes`).
#   - Rust-side tests in `tools/buildsys/src/manifest.rs`: feature
#     validation as seen by the higher-level build orchestrator.
#
# Run from the repo root:
#   bash twoliter/embedded/tests/test_rpm2eif_args.sh

set -eu -o pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RPM2EIF="${SCRIPT_DIR}/../rpm2eif"

if [[ ! -f "${RPM2EIF}" ]]; then
  echo "test_rpm2eif_args: rpm2eif not found at ${RPM2EIF}" >&2
  exit 1
fi

pass_count=0
fail_count=0

pass() { pass_count=$((pass_count + 1)); echo "  ok: $1"; }
fail() { fail_count=$((fail_count + 1)); echo "  FAIL: $1" >&2; }

# Run rpm2eif with the given flags and capture stdout+stderr and exit code.
# We set the minimum required env vars so imghelper's initial `${X:?}`
# checks succeed and we reach the flag-validation logic. `--package-dir`
# points at a non-existent path so that if validation passes, the script
# fails soon after on the missing RPMs and we can distinguish
# "validation-error exit" from "post-validation exit" via the error text.
run_rpm2eif() {
  local out
  out=$(
    VERSION_ID=x BUILD_ID=x IMAGE_NAME=x VARIANT=x VARIANT_NAME=x ARCH=x86_64 \
    BUILD_ID_TIMESTAMP=0 \
    bash "${RPM2EIF}" "$@" 2>&1
  ) || true
  printf "%s" "${out}"
}

# Assert that running rpm2eif with the given flags produces output that
# contains the expected substring AND is a validation-rejection (never
# reaches "=== Installing RPMs ===").
assert_rejects_with() {
  local name="$1"; shift
  local needle="$1"; shift
  local out
  out=$(run_rpm2eif "$@")
  if [[ "${out}" == *"${needle}"* ]] && [[ "${out}" != *"=== Installing RPMs ==="* ]]; then
    pass "${name}"
  else
    fail "${name}: expected rejection containing '${needle}', got: ${out}"
  fi
}

# Assert that validation *passes* -- the script reaches its RPM install
# step and then fails on the missing package dir. This confirms the
# combination is not gated by the EIF-flag allowlist.
assert_passes_validation() {
  local name="$1"; shift
  local out
  out=$(run_rpm2eif "$@")
  if [[ "${out}" == *"=== Installing RPMs ==="* ]]; then
    pass "${name}"
  else
    fail "${name}: validation should have passed, got: ${out}"
  fi
}

BASE=(
  --package-dir=/tmp/rpm2eif-test-no-such-dir
  --output-dir=/tmp/rpm2eif-test-out
  --external-kits-path=/tmp/rpm2eif-test-kits
  --with-standalone-image=yes
)

echo "Test 1: legal minimal flags pass validation"
assert_passes_validation "legal minimal flags" "${BASE[@]}"

echo
echo "Test 2: reject uefi-secure-boot=yes"
assert_rejects_with "uefi-secure-boot=yes rejected" "uefi-secure-boot" \
  "${BASE[@]}" --with-uefi-secure-boot=yes

echo
echo "Test 3: reject in-place-updates=yes"
assert_rejects_with "in-place-updates=yes rejected" "in-place-updates" \
  "${BASE[@]}" --with-in-place-updates=yes

echo
echo "Test 4: reject encrypted-storage=yes"
assert_rejects_with "encrypted-storage=yes rejected" "encrypted-storage" \
  "${BASE[@]}" --with-encrypted-storage=yes

echo
echo "Test 5: reject xfs-data-partition=yes"
assert_rejects_with "xfs-data-partition=yes rejected" "xfs-data-partition" \
  "${BASE[@]}" --with-xfs-data-partition=yes

echo
echo "Test 6: reject standalone-image=no"
assert_rejects_with "standalone-image=no rejected" "standalone-image" \
  "${BASE[@]/--with-standalone-image=yes/--with-standalone-image=no}"

echo
echo "Test 7: reject non-yes erofs-root-partition"
assert_rejects_with "erofs-root-partition=no rejected" "erofs-root-partition" \
  "${BASE[@]}" --with-erofs-root-partition=no

echo
echo "Test 8: accept erofs-root-partition=yes (parity with rpm2img default)"
assert_passes_validation "erofs-root-partition=yes accepted" \
  "${BASE[@]}" --with-erofs-root-partition=yes

echo
echo "Test 9: reject non-numeric --os-image-size-gib"
assert_rejects_with "os-image-size-gib=abc rejected" "not a non-negative integer" \
  "${BASE[@]}" --os-image-size-gib=abc

echo
echo "Test 10: accept --os-image-size-gib=0 (auto-size)"
assert_passes_validation "os-image-size-gib=0 accepted" \
  "${BASE[@]}" --os-image-size-gib=0

echo
echo "Test 11: accept --os-image-size-gib=2"
assert_passes_validation "os-image-size-gib=2 accepted" \
  "${BASE[@]}" --os-image-size-gib=2

echo
echo "Test 11a: reject negative --os-image-size-gib"
# A leading `-` is not part of the accepted integer regex, so a negative
# value must be rejected the same way a non-numeric one is.
assert_rejects_with "os-image-size-gib=-1 rejected" "not a non-negative integer" \
  "${BASE[@]}" --os-image-size-gib=-1

echo
echo "Test 11b: reject decimal --os-image-size-gib"
# A positive but non-integer value (e.g. 1.5) must also be rejected -- the
# validator is strict about integer form, not just sign.
assert_rejects_with "os-image-size-gib=1.5 rejected" "not a non-negative integer" \
  "${BASE[@]}" --os-image-size-gib=1.5

echo
echo "Test 11c: accept --eif-kernel-format=bzimage (default, sidecar loader)"
assert_passes_validation "eif-kernel-format=bzimage accepted" \
  "${BASE[@]}" --eif-kernel-format=bzimage

echo
echo "Test 11d: accept --eif-kernel-format=vmlinux (bare-metal PVH loader)"
assert_passes_validation "eif-kernel-format=vmlinux accepted" \
  "${BASE[@]}" --eif-kernel-format=vmlinux

echo
echo "Test 11e: reject unknown --eif-kernel-format value"
# A typo like `elf` must fail early: the enclave loader boots via bzImage,
# so silently falling through to a default would defeat the point of the
# selector.
assert_rejects_with "eif-kernel-format=elf rejected" "eif-kernel-format" \
  "${BASE[@]}" --eif-kernel-format=elf

echo
echo "Test 11f: accept --with-fips=yes"
assert_passes_validation "with-fips=yes accepted" \
  "${BASE[@]}" --with-fips=yes

echo
echo "Test 11g: accept --with-fips=no"
assert_passes_validation "with-fips=no accepted" \
  "${BASE[@]}" --with-fips=no

echo
echo "Test 11h: reject unknown --with-fips value"
assert_rejects_with "with-fips=maybe rejected" "--with-fips='maybe'" \
  "${BASE[@]}" --with-fips=maybe

echo
echo "Test 11i: FIPS cmdline guard (imghelper::check_fips_kernel_cmdline)"
# Called directly; reaching it through rpm2eif needs a full RPM set.
fips_guard() {
  (
    export IMAGE_NAME=x VARIANT=x ARCH=x86_64 VERSION_ID=x BUILD_ID=x
    # shellcheck source=../imghelper
    . "${SCRIPT_DIR}/../imghelper"
    check_fips_kernel_cmdline "$1"
  ) 2>&1
}
DM='dm-mod.create="root,,,ro,0 8 verity 1 /dev/vda1 /dev/vda2"'
for cmdline in \
    "fips=1 root=/dev/dm-0 ${DM} -- systemd.unit=fipscheck.target" \
    "root=/dev/dm-0 ${DM} fips=1" \
    "fips=1" \
    "fips=0 root=/dev/dm-0 fips=1" \
    'fips="1" root=/dev/dm-0' \
    '"fips=1" root=/dev/dm-0' \
    'dm="a -- b" fips=1 -- x' \
    "fips=1 -- fips=0"
do
  if out=$(fips_guard "${cmdline}"); then
    pass "guard accepts: ${cmdline}"
  else
    fail "guard should accept '${cmdline}', got: ${out}"
  fi
done
for cmdline in \
    "root=/dev/dm-0 ${DM}" \
    "root=/dev/dm-0 ${DM} -- fips=1" \
    "fips=0 root=/dev/dm-0" \
    "xfips=1 fips=10 root=/dev/dm-0" \
    "fips=1 root=/dev/dm-0 ${DM} fips=0 -- systemd.unit=fipscheck.target" \
    'root=/dev/dm-0 log_prefix=" fips=1 "' \
    'dm="a -- fips=1" -- x' \
    ""
do
  if out=$(fips_guard "${cmdline}"); then
    fail "guard should reject '${cmdline}'"
  elif [[ "${out}" == *"release-fips"* ]]; then
    pass "guard rejects: '${cmdline}'"
  else
    fail "guard rejected '${cmdline}' without pointing at release-fips: ${out}"
  fi
done

echo
echo "Test 11j: kernel HMAC round trip (generate_hmac / check_hmac)"
hmac_dir="$(mktemp -d)"
printf 'fake kernel' >"${hmac_dir}/vmlinuz"
hmac_check() {
  (
    export IMAGE_NAME=x VARIANT=x ARCH=x86_64 VERSION_ID=x BUILD_ID=x
    # shellcheck source=../imghelper
    . "${SCRIPT_DIR}/../imghelper"
    [[ "$1" == "generate" ]] && generate_hmac "${hmac_dir}/vmlinuz"
    check_hmac "${hmac_dir}/vmlinuz"
  ) 2>&1
}
if out=$(hmac_check generate); then
  pass "check_hmac accepts a fresh HMAC"
else
  fail "check_hmac rejected a fresh HMAC: ${out}"
fi
expected_hmac="$(openssl sha512 -hmac FIPS-FTW-RHT2009 -hex "${hmac_dir}/vmlinuz" | awk '{ print $2 }')"
if [[ "$(cat "${hmac_dir}/.vmlinuz.hmac")" == "${expected_hmac}  vmlinuz" ]]; then
  pass "HMAC file matches 'openssl sha512 -hmac FIPS-FTW-RHT2009'"
else
  fail "unexpected HMAC file: $(cat "${hmac_dir}/.vmlinuz.hmac")"
fi
printf 'tampered' >>"${hmac_dir}/vmlinuz"
if out=$(hmac_check verify); then
  fail "check_hmac accepted a tampered kernel"
else
  pass "check_hmac rejects a tampered kernel"
fi
rm -rf "${hmac_dir}"

echo
echo "Test 11k: bootconfig snippets concatenate line by line (collect_bootconfig_snippets)"
snippet_dir="$(mktemp -d)"
printf 'kernel.a = 1' >"${snippet_dir}/10-a.conf"
printf 'kernel.fips = 1\n' >"${snippet_dir}/20-b.conf"
printf 'init.systemd.unit = fipscheck.target' >"${snippet_dir}/30-c.conf"
if out=$(
  (
    export IMAGE_NAME=x VARIANT=x ARCH=x86_64 VERSION_ID=x BUILD_ID=x
    # shellcheck source=../imghelper
    . "${SCRIPT_DIR}/../imghelper"
    collect_bootconfig_snippets "${snippet_dir}" "${snippet_dir}.out"
  ) 2>&1
); then
  expected=$'kernel.a = 1\nkernel.fips = 1\ninit.systemd.unit = fipscheck.target\n'
  if [[ "$(cat "${snippet_dir}.out"; echo x)" == "${expected}x" ]]; then
    pass "snippets without a final newline stay on their own line"
  else
    fail "unexpected collected snippets: $(cat -A "${snippet_dir}.out")"
  fi
else
  fail "collect_bootconfig_snippets failed: ${out}"
fi
rm -rf "${snippet_dir}" "${snippet_dir}.out"

echo
echo "Test 12: reject unknown argument"
assert_rejects_with "unknown arg rejected" "Unknown argument" \
  "${BASE[@]}" --this-flag-does-not-exist=1

echo
echo "Test 13: all conflicts reported in a single run"
# Regression guard: rpm2eif should report every failing flag, not stop at
# the first. The user should see the full picture in one build cycle.
out=$(run_rpm2eif \
  "${BASE[@]/--with-standalone-image=yes/--with-standalone-image=no}" \
  --with-uefi-secure-boot=yes \
  --with-in-place-updates=yes \
  --with-encrypted-storage=yes)
missing=()
for needle in \
    "uefi-secure-boot" \
    "in-place-updates" \
    "encrypted-storage" \
    "standalone-image"
do
  if [[ "${out}" != *"${needle}"* ]]; then
    missing+=("${needle}")
  fi
done
if (( ${#missing[@]} == 0 )); then
  pass "all four conflicts reported at once"
else
  fail "missing conflict messages: ${missing[*]}; output: ${out}"
fi

echo
echo "Results: ${pass_count} passed, ${fail_count} failed"
if [[ "${fail_count}" -gt 0 ]]; then
  exit 1
fi
