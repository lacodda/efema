# What every server's script shares. Sourced, not run.
#
# The scripts run under `bash -e`: a curl to a server that is not up yet -
# refused or reset - is let through to its loop with `|| true`.

set -euo pipefail

folder=efema-test
user=efema-ci
password=not-a-secret-a-throwaway-share

# Says a variable to the steps after this one.
say() {
  echo "$1=$2" >> "$GITHUB_ENV"
}

# Says the share's address and the login that reads and writes it.
say_share() {
  say EFEMA_TEST_DAV "$1"
  say EFEMA_TEST_DAV_USER "$2"
  say EFEMA_TEST_DAV_PASSWORD "$3"
}

# Says the address and the login that reads the same folder and writes
# nothing - or, with nothing to say, that the server has one login only.
say_reader() {
  say EFEMA_TEST_DAV_READER "${1:-}"
  say EFEMA_TEST_DAV_READER_USER "${2:-}"
  say EFEMA_TEST_DAV_READER_PASSWORD "${3:-}"
}

# Writes which release of the server runs, to the log and the job's summary.
release() {
  echo "$SERVER $1"
  echo "$SERVER $1" >> "$GITHUB_STEP_SUMMARY"
}

# Waits until `url` answers a login with a listing.
up() {
  local url="$1" login="$2"
  for _ in $(seq 240); do
    code="$(curl -s -o /dev/null -w '%{http_code}' -u "$login" -X PROPFIND -H 'Depth: 0' "$url" || true)"
    [ "$code" = 207 ] && return 0
    sleep 1
  done
  echo "$url answers $code"
  docker logs share 2>&1 | tail -50
  return 1
}
