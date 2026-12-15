#!/usr/bin/env bash
# QEMU integration test for the kernel time service (UCF TIME-001).
# Invoked by `make test-time`; design notes: docs/architecture/time-service.md.
set -uo pipefail
: "${KERNEL_ELF:?KERNEL_ELF must point at the built kernel}"
STATE_DIR="${STATE_DIR:-.state}"
PYTHON="${PYTHON:-python3}"
QEMU_CPU="${QEMU_CPU:--cpu max}"
PORT="${TIME_TEST_SNTP_PORT:-12300}"
OUT="$STATE_DIR/time_test"
mkdir -p "$OUT"

fail() { echo "test-time: $*"; exit 1; }

# run_case <name> <qemu -rtc base> <sntp args | none> <command batch>...
run_case() {
  local name="$1" rtc="$2" sntp="$3"; shift 3
  local log="$OUT/$name.log" fifo="$OUT/$name.serial" spid="" qpid catpid
  rm -f "$fifo.in" "$fifo.out" "$log"
  mkfifo "$fifo.in" "$fifo.out"
  if [ "$sntp" != none ]; then
    # shellcheck disable=SC2086
    "$PYTHON" tools/time_test/sntp_server.py --port "$PORT" $sntp & spid=$!
  fi
  cat "$fifo.out" > "$log" & catpid=$!
  # shellcheck disable=SC2086
  qemu-system-aarch64 -M virt $QEMU_CPU -smp 4 -m 512M -display none -monitor none \
    -device virtio-gpu-pci -device virtio-net-pci,netdev=net0 -netdev user,id=net0 \
    -rtc base="$rtc" -serial pipe:"$fifo" -kernel "$KERNEL_ELF" & qpid=$!
  exec 3>"$fifo.in"
  for _ in $(seq 1 300); do grep -q "uart cli ready" "$log" 2>/dev/null && break; sleep 1; done
  for batch in "$@"; do printf '%b' "$batch" >&3; sleep 8; done
  exec 3>&-
  kill "$qpid" 2>/dev/null; wait "$qpid" 2>/dev/null
  kill "$catpid" 2>/dev/null
  if [ -n "$spid" ]; then kill "$spid" 2>/dev/null; wait "$spid" 2>/dev/null; fi
  grep -q "uart cli ready" "$log" || fail "$name: CLI never came up (see $log)"
}
expect() {
  grep -Eq "$2" "$OUT/$1.log" && return 0
  # CI does not keep the log, so show its time lines here.
  grep -an 'time\|rtc\|ntp' "$OUT/$1.log" | tail -n 25
  fail "$1: missing /$2/ (see $OUT/$1.log)"
}

# 1. RTC seed, then SNTP sync against the local responder (single operator
#    server => quorum 1; +~270 s step is inside the 1-day unquorate limit).
run_case rtc_ntp 2031-05-17T10:20:30 "--unix 1936779900" \
  'time auto off\ntime status\ntime rtc\n' \
  'time server 10.0.2.2:12300\ntime sync\ntime now\n' \
  'python -c "import time; print(time.time_quality(), time.time() > 1936779000, time.ticks_ms() > 0)"\n'
expect rtc_ntp 'nexusai: time rtc=pl031 value=2031-05-17T10:2[0-9]:[0-9]{2}Z decision=accept'
expect rtc_ntp 'time: 2031-05-17T10:2[0-9]:[0-9]{2}Z source=rtc'
expect rtc_ntp 'time: rtc pl031 2031-05-17T10:2[0-9]:[0-9]{2}Z'
expect rtc_ntp 'time: server override 10\.0\.2\.2:12300'
expect rtc_ntp 'time: synced source=ntp agreeing=1/1 offset_ms=[0-9]+'
expect rtc_ntp 'time: 2031-05-17T10:(2[5-9]|3[0-9]):[0-9]{2}Z source=ntp'
expect rtc_ntp 'ntp True True'
# Persisted security-log stamps (utc=/tq=) are pinned by host guards.  In
# this QEMU harness /var/log/audit.log stays empty: the idle-gated flusher in
# task_service_io does not run here (2026-09-29, see SVC plan / core-kernel-02).
# Re-add `cat /var/log/audit.log` + `utc=…Z tq=(rtc|ntp) tick=` and
# `actor=time action=set target=wall_clock` once SVC's service pump lands.

# 2. RTC below the build floor is refused; the clock stays unset.
run_case below_floor 1999-01-01T00:00:00 none 'time auto off\ntime status\n'
expect below_floor 'nexusai: time rtc=pl031 value=1999-01-01T00:00:[0-9]{2}Z decision=below-floor'
expect below_floor 'time: not set \(source=unset\)'

# 3. A reply that does not echo our nonce is rejected; RTC time survives.
# The rejected reply is ignored and the wait runs to its timeout, so
# `time now` goes in its own batch (it was cut off when QEMU was killed).
run_case bad_origin 2031-05-17T10:20:30 "--unix 1936779900 --bad-origin" \
  'time auto off\ntime server 10.0.2.2:12300\ntime sync\n' \
  'time now\n'
expect bad_origin 'time: sync failed \(NTP server responded with invalid/unsynchronized data\)'
expect bad_origin 'time: 2031-05-17T10:2[0-9]:[0-9]{2}Z source=rtc'

echo "test-time: PASS"
