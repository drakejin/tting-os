#!/usr/bin/env bash
# 개발판을 빌드 · 실행 · 디버깅한다. 인자 없이 부르면 번호 메뉴를 띄우고, 명령을 주면 그것만 한다.
#   bash apps/scripts/dev.sh              # 메뉴
#   bash apps/scripts/dev.sh run          # 서버를 빌드하고 tauri dev 로 띄운다
#   bash apps/scripts/dev.sh test config  # cargo test -p tting-os-config
#   bash apps/scripts/dev.sh help         # 명령 목록
# 개발판은 설치판과 나란히 돈다 — 데이터 TTING_HOME(기본 ~/.tting-dev) · 포트 7992/7993 · 식별자 ai.tting.os.dev.
# 바꾸려면 TTING_HOME · TTING_OS_APP_PORT · TTING_OS_MEMORY_PORT 를 주고 부른다. 로그 수준은 TTING_OS_LOG(예: debug).
# VS Code 의 .vscode/tasks.json · launch.json 도 이 스크립트를 부른다 (디버깅은 CodeLLDB). macOS 기준(lldb · lsof)이다.
set -euo pipefail
self="$(cd "$(dirname "$0")" && pwd -P)/$(basename "$0")"
root="$(cd "$(dirname "$self")/.." && pwd -P)"
desktop="$root/src/apps/desktop"
bin="${CARGO_TARGET_DIR:-$root/target}/debug"
dev_home="${TTING_HOME:-$HOME/.tting-dev}"
app_port="${TTING_OS_APP_PORT:-7992}"
mem_port="${TTING_OS_MEMORY_PORT:-7993}"
dev_id="ai.tting.os.dev"
# tauri.conf.json 의 devUrl
vite_port=5373
vite_url="http://127.0.0.1:$vite_port"
# 식별자가 설치판(ai.tting.os)과 같으면 단일 실행 플러그인이 설치판에 넘기고 바로 끝난다.
# tauri dev 가 cargo 에 넘기는 TAURI_CONFIG 와 글자까지 같아야 run · debug 를 오가도 다시 빌드하지 않는다.
# beforeDevCommand 는 지우고 vite 는 이 스크립트가 띄운다 (VS Code 디버그와 나눠 쓴다).
tauri_config="{\"build\":{\"beforeDevCommand\":null},\"identifier\":\"$dev_id\"}"

# rustup 이 PATH 에 넣지 않은 셸에서도 cargo 를 찾는다
command -v cargo >/dev/null || [ ! -f "$HOME/.cargo/env" ] || . "$HOME/.cargo/env"
cd "$root"

die() { echo "$*" >&2; exit 1; }
need() { command -v "$1" >/dev/null || die "$1 not found — $2"; }

listener() { { lsof -nP -tiTCP:"$1" -sTCP:LISTEN 2>/dev/null || true; } | head -1; }

# 그 포트에서 듣는 것이 target/debug 의 개발판 서버면 PID. 설치판 서버 같은 다른 프로세스는 건드리지 않는다.
dev_pid() {
  local pid
  pid="$(listener "$2")"
  [ -n "$pid" ] || return 0
  case "$(ps -p "$pid" -o comm= 2>/dev/null)" in
    "$bin/$1" | */debug/"$1") echo "$pid" ;;
  esac
}

dev_desktop_pid() {
  ps -axo pid=,comm= | awk -v exe="$bin/tting-os-desktop" '$2 == exe { print $1; exit }'
}

server_name() {
  case "${1:-}" in
    app | app-server) echo tting-os-app-server ;;
    memory | memory-server) echo tting-os-memory-server ;;
  esac
}

server_port() {
  if [ "$1" = tting-os-app-server ]; then echo "$app_port"; else echo "$mem_port"; fi
}

lldb_cmd() {
  if command -v rust-lldb >/dev/null; then echo rust-lldb; else echo lldb; fi
}

# 개발자 모드가 꺼져 있으면 macOS 가 디버거를 붙일 때마다 관리자 암호를 묻는다
debug_hint() {
  command -v DevToolsSecurity >/dev/null || return 0
  DevToolsSecurity -status 2>/dev/null | grep -q "currently enabled" && return 0
  echo "   macOS 가 디버거 권한(관리자 암호)을 물으면 승인한다. 묻지 않게 하려면: sudo DevToolsSecurity -enable"
}

use_dev_env() {
  [ "$dev_home" != "$HOME/.tting" ] || echo "warning: TTING_HOME is the installed app's data folder ($dev_home)" >&2
  export TTING_HOME="$dev_home" TTING_OS_APP_PORT="$app_port" TTING_OS_MEMORY_PORT="$mem_port"
  export RUST_BACKTRACE="${RUST_BACKTRACE:-1}"
  mkdir -p "$dev_home/logs"
}

ensure_setup() {
  local d
  [ -d "$root/node_modules" ] || { cmd_setup; return; }
  for d in lindera-ko-dic lindera-ipadic lindera-jieba; do
    [ -f "$root/.cache/lindera-dicts/$d/metadata.json" ] || { cmd_setup; return; }
  done
}

no_dev_desktop() {
  local pid
  pid="$(dev_desktop_pid)"
  [ -z "$pid" ] || die "the dev app is already running (pid $pid) — quit it first (tray → Quit)"
}

build_servers() {
  need cargo "install Rust: https://rustup.rs"
  echo "== build servers · CLI (debug)"
  cargo build -p tting-os-app-server -p tting-os-memory-server -p tting-os-cli
}

build_desktop() {
  need cargo "install Rust: https://rustup.rs"
  echo "== build desktop (debug)"
  # tauri dev 와 같게: src-tauri 에서 --no-default-features, 같은 TAURI_CONFIG
  (cd "$desktop/src-tauri" && TAURI_CONFIG="$tauri_config" cargo build --no-default-features --bin tting-os-desktop)
}

vite_pgid=""

# 이미 떠 있으면(VS Code 디버그 · 다른 run) 그것을 쓴다. 인자를 주면 출력을 그 파일로 보낸다.
start_vite() {
  local i
  if [ -n "$(listener "$vite_port")" ]; then
    echo "== vite already running ($vite_url)"
    return
  fi
  echo "== vite ($vite_url${1:+, log $1})"
  # 따로 프로세스 그룹에 띄워 lldb 에서 누른 Ctrl-C 가 닿지 않게 한다
  set -m
  if [ -n "${1:-}" ]; then
    pnpm --dir "$desktop" dev </dev/null >>"$1" 2>&1 &
  else
    pnpm --dir "$desktop" dev </dev/null &
  fi
  vite_pgid=$!
  disown
  set +m
  for i in $(seq 1 120); do
    curl -fsS -o /dev/null "$vite_url" 2>/dev/null && return
    kill -0 "$vite_pgid" 2>/dev/null || die "vite exited${1:+ — see $1}"
    sleep 0.5
  done
  die "vite did not answer on $vite_url"
}

stop_vite() {
  [ -n "$vite_pgid" ] || return 0
  kill -- "-$vite_pgid" 2>/dev/null || true
  vite_pgid=""
}

stop_dev_servers() {
  local name pid
  for name in tting-os-app-server tting-os-memory-server; do
    pid="$(dev_pid "$name" "$(server_port "$name")")"
    [ -z "$pid" ] || kill "$pid" 2>/dev/null || true
  done
}

# run · debug 가 끝나면 띄운 vite 를 내리고, 데스크톱 없이 남은 개발판 서버(lldb 가 데스크톱을 죽인 경우)를 내린다
cleanup() {
  stop_vite
  [ -n "$(dev_desktop_pid)" ] || stop_dev_servers
}

on_exit() {
  trap cleanup EXIT
  trap 'exit 129' HUP
  trap 'exit 143' TERM
}

cmd_setup() {
  need cargo "install Rust: https://rustup.rs"
  need pnpm "install Node.js 22 and pnpm 10"
  echo "== rust toolchain (rust-toolchain.toml)"
  rustup show active-toolchain >/dev/null 2>&1 || rustup toolchain install
  echo "== pnpm install"
  pnpm install --frozen-lockfile
  echo "== lindera dictionaries"
  bash "$root/scripts/lindera/fetch.sh"
}

cmd_build() {
  build_servers
  build_desktop
  echo "== built: $bin/{tting-os-desktop,tting-os-app-server,tting-os-memory-server,tting-os}"
}

cmd_run() {
  use_dev_env
  no_dev_desktop
  ensure_setup
  # 데스크톱 워치독은 target/debug 에서 서버를 찾는다 (tauri dev 는 데스크톱만 빌드한다)
  build_servers
  on_exit
  start_vite
  echo "== tauri dev (data $dev_home · ports $app_port/$mem_port · id $dev_id)"
  (cd "$desktop" && pnpm tauri dev --config "$tauri_config")
}

cmd_debug() {
  local lldb
  use_dev_env
  no_dev_desktop
  ensure_setup
  build_servers
  build_desktop
  on_exit
  start_vite "$dev_home/logs/vite.log"
  lldb="$(lldb_cmd)"
  echo "== $lldb (data $dev_home · ports $app_port/$mem_port · id $dev_id)"
  echo "   예: b tting_os_desktop_lib::run · b watchdog.rs:<줄> → run → bt · n · s · c → quit"
  echo "   서버 코드는 앱이 뜬 뒤 다른 터미널에서 'dev.sh attach app' 으로 붙는다"
  debug_hint
  "$lldb" "$bin/tting-os-desktop"
}

cmd_attach() {
  local name pid lldb
  name="$(server_name "${1:-}")"
  [ -n "$name" ] || die "usage: dev.sh attach app|memory"
  pid="$(dev_pid "$name" "$(server_port "$name")")"
  [ -n "$pid" ] || die "no dev $name on :$(server_port "$name") — start the app first (dev.sh run · debug)"
  lldb="$(lldb_cmd)"
  echo "== $lldb → $name (pid $pid)"
  echo "   붙으면 멈춘다: 중단점을 걸고 c 로 이어 간다. 끝낼 때 detach → quit"
  echo "   20초 넘게 멈춰 두면 데스크톱 워치독이 서버를 다시 띄워 디버깅이 끊긴다"
  debug_hint
  exec "$lldb" -p "$pid"
}

# VS Code launch.json 의 Attach 가 부른다: CodeLLDB 가 읽을 attach 명령을 파일로 둔다
cmd_attach_file() {
  local name pid out
  name="$(server_name "${1:-}")"
  [ -n "$name" ] || die "usage: dev.sh attach-file app|memory"
  pid="$(dev_pid "$name" "$(server_port "$name")")"
  [ -n "$pid" ] || die "no dev $name on :$(server_port "$name") — start the app first (Desktop (LLDB) · dev.sh run)"
  out="$root/.cache/dev/attach-${name#tting-os-}.lldb"
  mkdir -p "$(dirname "$out")"
  echo "process attach --pid $pid" >"$out"
  echo "== attach $name (pid $pid)"
  debug_hint
}

cmd_servers() {
  local name pid stopped=""
  build_servers
  for name in tting-os-app-server tting-os-memory-server; do
    pid="$(dev_pid "$name" "$(server_port "$name")")"
    if [ -n "$pid" ]; then
      kill "$pid"
      stopped="$stopped $name"
    fi
  done
  if [ -z "$stopped" ]; then
    echo "== no dev servers running — the next run uses the new build"
  elif [ -n "$(dev_desktop_pid)" ]; then
    echo "== stopped$stopped — the app's watchdog starts the new build within ~20s"
  else
    echo "== stopped$stopped (no dev app running)"
  fi
}

cmd_logs() {
  local d="$dev_home/logs" f
  mkdir -p "$d"
  for f in tting-os-desktop tting-os-app-server tting-os-memory-server vite; do touch "$d/$f.log"; done
  echo "== $d"
  exec tail -n 20 -F "$d/tting-os-desktop.log" "$d/tting-os-app-server.log" "$d/tting-os-memory-server.log" "$d/vite.log"
}

# test [crate|all] [filter...] — crate 는 tting-os- 를 빼고 써도 된다
cmd_test() {
  local pkg="${1:-all}"
  [ $# -eq 0 ] || shift
  need cargo "install Rust: https://rustup.rs"
  if [ "$pkg" = all ]; then
    echo "== cargo test --workspace $*"
    cargo test --workspace -- "$@"
  else
    case "$pkg" in tting-os-*) ;; *) pkg="tting-os-$pkg" ;; esac
    echo "== cargo test -p $pkg $*"
    cargo test -p "$pkg" -- "$@"
  fi
}

# CI(.github/workflows/ci.yml)의 checks · clippy 와 같다
cmd_check() {
  need cargo "install Rust: https://rustup.rs"
  echo "== i18n"
  pnpm i18n:check
  echo "== settings"
  pnpm settings:check
  echo "== cfg"
  bash "$root/scripts/check-cfg.sh"
  echo "== typecheck"
  pnpm -r typecheck
  echo "== clippy"
  cargo clippy --workspace --all-targets -- -D warnings
}

cmd_ui() {
  [ -z "$(listener "$vite_port")" ] || die "port $vite_port is already in use (vite of a dev app?) — stop it first"
  echo "== UI with fixture data: $vite_url"
  exec pnpm --dir "$desktop" dev:fixture --open
}

# VS Code 디버그가 데스크톱보다 먼저 띄운다 (tasks.json 의 dev: vite)
cmd_vite() {
  if [ -n "$(listener "$vite_port")" ]; then
    echo "== vite already running ($vite_url)"
    return
  fi
  exec pnpm --dir "$desktop" dev
}

cmd_reset() {
  local real a
  real="$(cd "$dev_home" 2>/dev/null && pwd -P || echo "$dev_home")"
  for a in "$dev_home" "$real"; do
    case "${a%/}" in
      "" | "$HOME" | "$HOME/.tting") die "refusing to delete $dev_home" ;;
    esac
  done
  [ -z "$(dev_desktop_pid)" ] || die "the dev app is running — quit it first"
  stop_dev_servers
  [ -e "$dev_home" ] || { echo "== nothing to delete ($dev_home)"; return; }
  if [ "${1:-}" != "-y" ]; then
    read -r -p "delete $dev_home ? [y/N] " a || a=""
    case "$a" in y | Y) ;; *) echo "== kept"; return ;; esac
  fi
  rm -rf -- "$dev_home"
  echo "== deleted $dev_home"
}

usage() {
  cat <<EOF
usage: bash apps/scripts/dev.sh [command]   (명령이 없으면 메뉴)
  setup                      처음 한 번: 도구 확인 · pnpm install · lindera 사전
  build                      디버그 빌드 (데스크톱 · 서버 · CLI)
  run                        서버 빌드 → tauri dev (화면 핫 리로드)
  debug                      lldb 로 데스크톱 실행 (중단점)
  attach app|memory          lldb 를 개발판 app-server / memory-server 에 붙임
  servers                    서버만 다시 빌드 → 워치독이 새 바이너리로 띄움
  logs                       데스크톱 · 서버 · vite 로그 따라 보기
  test [crate|all] [filter]  cargo test (예: test config · test all my_test)
  check                      CI 검사 (i18n · settings · cfg · typecheck · clippy)
  ui                         브라우저에서 화면만 (fixture)
  reset [-y]                 개발 데이터 지우기
data $dev_home · ports $app_port/$mem_port · id $dev_id
EOF
}

# 메뉴의 명령은 따로 띄운다: Ctrl-C 는 그 명령만 끝내고 메뉴로 돌아온다
invoke() { bash "$self" "$@" || echo "-- exit $?"; }

menu() {
  local pick w c f
  trap ':' INT
  while :; do
    echo
    echo "tting-os dev  data $dev_home · ports $app_port/$mem_port · id $dev_id"
    cat <<'EOF'
  1) setup    처음 한 번: 도구 확인 · pnpm install · lindera 사전
  2) build    디버그 빌드 (데스크톱 · 서버 · CLI)
  3) run      서버 빌드 → tauri dev (화면 핫 리로드)
  4) debug    lldb 로 데스크톱 실행 (중단점)
  5) attach   lldb 를 개발판 app-server / memory-server 에 붙임
  6) servers  서버만 다시 빌드 → 워치독이 새 바이너리로 띄움
  7) logs     데스크톱 · 서버 · vite 로그 따라 보기
  8) test     cargo test (크레이트 · 필터)
  9) check    CI 검사 (i18n · settings · cfg · typecheck · clippy)
 10) ui       브라우저에서 화면만 (fixture)
 11) reset    개발 데이터 지우기
  q) 끝내기
EOF
    read -r -p "> " pick || break
    case "$pick" in
      1 | setup) invoke setup ;;
      2 | build) invoke build ;;
      3 | run) invoke run ;;
      4 | debug) invoke debug ;;
      5 | attach)
        read -r -p "app / memory [app]: " w || w=""
        invoke attach "${w:-app}"
        ;;
      6 | servers) invoke servers ;;
      7 | logs) invoke logs ;;
      8 | test)
        read -r -p "crate (예: config, 빈칸 = 전체): " c || c=""
        read -r -p "filter (빈칸 = 모두): " f || f=""
        if [ -n "$f" ]; then invoke test "${c:-all}" "$f"; else invoke test "${c:-all}"; fi
        ;;
      9 | check) invoke check ;;
      10 | ui) invoke ui ;;
      11 | reset) invoke reset ;;
      q | quit | exit) break ;;
      "") ;;
      *) echo "? $pick" ;;
    esac
  done
}

cmd="${1:-}"
[ $# -eq 0 ] || shift
case "$cmd" in
  "") if [ -t 0 ]; then menu; else usage; fi ;;
  menu) menu ;;
  setup | build | run | debug | attach | attach-file | servers | logs | test | check | ui | vite | reset)
    "cmd_${cmd//-/_}" "$@"
    ;;
  help | -h | --help) usage ;;
  *)
    usage >&2
    exit 2
    ;;
esac
