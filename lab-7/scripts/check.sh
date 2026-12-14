#!/bin/sh
set -eu

kernel=${1:-kernel-qemu.elf}
qemu=${QEMU:-qemu-system-riscv64}
objdump=${OBJDUMP:-rust-objdump}
qemu_log=$(mktemp -t lab7-qemu.XXXXXX)
asm_log=$(mktemp -t lab7-asm.XXXXXX)
qemu_pid=

cleanup() {
    if [ -n "$qemu_pid" ] && kill -0 "$qemu_pid" 2>/dev/null; then
        kill "$qemu_pid" 2>/dev/null || true
        wait "$qemu_pid" 2>/dev/null || true
    fi
    rm -f "$qemu_log" "$asm_log"
}
trap cleanup EXIT INT TERM

fail_with_log() {
    echo "$1" >&2
    echo 'QEMU output:' >&2
    sed -n '1,260p' "$qemu_log" >&2
    exit 1
}

check_failures() {
    if grep -Ei 'kernel panic|unhandled (user )?trap|invalid stack fault|lab-[67].*FAIL' "$qemu_log" >/dev/null; then
        fail_with_log 'kernel panic, unexpected trap, or test failure'
    fi
}

require_output() {
    grep -F "$1" "$qemu_log" >/dev/null 2>&1 \
        || fail_with_log "missing expected output: $1"
}

"$objdump" -d "$kernel" >"$asm_log"
grep -F '<__switch>:' "$asm_log" >/dev/null \
    || fail_with_log 'missing __switch'
grep -F '<user_vector>:' "$asm_log" >/dev/null \
    || fail_with_log 'missing user_vector'
grep -F '<user_restore>:' "$asm_log" >/dev/null \
    || fail_with_log 'missing user_restore'
grep -E '[[:space:]]sret([[:space:]]|$)' "$asm_log" >/dev/null \
    || fail_with_log 'missing sret'

"$qemu" -machine virt -bios none -kernel "$kernel" -m 128M -smp 2 \
    -nographic -global virtio-mmio.force-legacy=true \
    -drive file=disk.img,if=none,format=raw,id=x0 \
    -device virtio-blk-device,drive=x0,bus=virtio-mmio-bus.0 >"$qemu_log" 2>&1 &
qemu_pid=$!

attempt=0
while [ "$attempt" -lt 300 ]; do
    check_failures
    if grep -F 'lab-7 user syscall test: PASS' "$qemu_log" >/dev/null 2>&1; then
        break
    fi
    if ! kill -0 "$qemu_pid" 2>/dev/null; then
        fail_with_log 'QEMU exited before Lab 7 completed'
    fi
    attempt=$((attempt + 1))
    sleep 0.1
done

for output in \
    'lab-6 process-table test: PASS' \
    'lab-6 scheduler test: PASS' \
    'lab-6 preemption test: PASS' \
    'lab-6 fork test: PASS' \
    'lab-6 wait-exit test: PASS' \
    'lab-6 sleep-wakeup test: PASS' \
    'lab-6 sleeplock test: PASS' \
    'lab-6 syscall test: PASS' \
    'lab-7 layout:' \
    'lab-7 bitmap test: PASS' \
    'lab-7 virtio irq test: PASS' \
    'lab-7 buffer read-write test: PASS' \
    'lab-7 bitmap allocation test: PASS' \
    'lab-7 persistent read-write test: PASS' \
    'lab-7 buffer cache test: PASS' \
    'lab-7 shared cache test: PASS' \
    'lab-7 user syscall test: PASS'; do
    require_output "$output"
done

check_failures

disk_bytes=$(wc -c < disk.img | tr -d '[:space:]')
[ "$disk_bytes" -eq 33632256 ] || fail_with_log "unexpected disk image size: $disk_bytes"

# Read the backing image directly after the guest has finished all disk operations.
payload=$(dd if=disk.img bs=8 skip=9728 count=1 status=none)
[ "$payload" = LAB7DATA ] || fail_with_log 'user write did not persist in the backing image'
for bitmap in 1 18; do
    dd if=disk.img bs=4096 skip="$bitmap" count=1 status=none | cmp -s -n 4096 - /dev/zero \
        || fail_with_log "bitmap block $bitmap was not cleared on disk"
done

sed -n '1,260p' "$qemu_log"
echo 'lab-7 disk image persistence: PASS'
echo 'lab-7 check: PASS'
