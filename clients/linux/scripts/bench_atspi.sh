#!/usr/bin/env bash
# 仅测量合成 GTK 表单；使用私有会话和无障碍总线。窗口显示在当前显示器上。
# clients/linux/scripts/bench_atspi.sh [REPEATS] [ROWS]
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/../../.." && pwd)
REPEATS=${1:-30}
ROWS=${2:-13}
if ! [[ $REPEATS =~ ^([1-9][0-9]?|100)$ && $ROWS =~ ^([1-9][0-9]?|100)$ ]]; then
  printf 'REPEATS 和 ROWS 必须为 1 至 100 的整数\n' >&2
  exit 2
fi
if [[ ${TUXDIVE_BENCH_INNER:-} != 1 ]]; then
  cargo build --quiet --release --locked --manifest-path "$ROOT/clients/Cargo.toml" -p freefall-linux --example atspi_bench
  exec env TUXDIVE_BENCH_INNER=1 dbus-run-session -- "$0" "$@"
fi

SCRATCH=$(mktemp -d)
PIDS=()
cleanup() {
  for p in "${PIDS[@]}"; do
    if kill -0 "$p" 2>/dev/null; then kill "$p"; fi
    wait "$p" || : # 清理时进程正常收到 SIGTERM
  done
  rm -rf -- "$SCRATCH"
}
trap cleanup EXIT
if [[ -n ${WAYLAND_DISPLAY:-} && $WAYLAND_DISPLAY != /* ]]; then
  export WAYLAND_DISPLAY="$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY"
fi
export XDG_RUNTIME_DIR="$SCRATCH" GSETTINGS_BACKEND=memory GIO_USE_VFS=local
export NO_AT_BRIDGE=0 GTK_A11Y=atspi
unset AT_SPI_BUS_ADDRESS
env -u DISPLAY /usr/libexec/at-spi-bus-launcher --launch-immediately >"$SCRATCH/atspi.log" 2>&1 &
PIDS+=($!)
if ! gdbus wait --session --timeout 5 org.a11y.Bus; then
  cat "$SCRATCH/atspi.log" >&2
  exit 1
fi
start_fixture() {
  local ready=$1 pid
  shift
  /usr/bin/python3 -I "$ROOT/clients/linux/fixtures/gtk_bench_fixture.py" "$ready" "$@" >"$ready.log" 2>&1 &
  pid=$!
  PIDS+=("$pid")
  for _ in $(seq 200); do
    [[ -s $ready ]] && return 0
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.05
  done
  cat "$ready.log" >&2
  exit 1
}
start_fixture "$SCRATCH/ready" --rows "$ROWS"
args=("${PIDS[-1]}" "$REPEATS" "$SCRATCH/ready.change")
if [[ ${TUXDIVE_BENCH_SLOW_PEER:-0} == 1 ]]; then
  start_fixture "$SCRATCH/peer" --rows 1 --slow-peer
  args+=("${PIDS[-1]}")
fi
"$ROOT/clients/target/release/examples/atspi_bench" "${args[@]}"
