# What every service's script shares. Sourced, not run.
#
# The scripts run under `bash -e`: a curl to a service that is not up yet -
# refused or reset - is let through to its loop with `|| true`, or the first
# reset would fail the step (as it failed the first push of v0.12.0).

set -euo pipefail

bucket=efema-test
endpoint=http://127.0.0.1:9000
# Each service is told this domain, and serves the bucket as a host under it
# too: the name is this machine by definition, so nothing has to resolve it.
domain=localhost
region=us-east-1

# Says a variable to the steps after this one.
say() {
  echo "$1=$2" >> "$GITHUB_ENV"
}

# Says the bucket - its address with the bucket as the path, and the one with
# the bucket as the host - its region and what the service does with
# `If-None-Match: *`: `honoured`, or `ignored`.
say_bucket() {
  say EFEMA_TEST_BUCKET "$endpoint/$bucket"
  say EFEMA_TEST_BUCKET_BY_HOST "http://$bucket.$domain:9000"
  say EFEMA_TEST_BUCKET_REGION "$region"
  say EFEMA_TEST_BUCKET_CONDITION "$1"
}

# Writes which release of the service runs, to the log and the job's summary.
release() {
  echo "$SERVICE $1"
  echo "$SERVICE $1" >> "$GITHUB_STEP_SUMMARY"
}

# Waits until the service answers anything at all on its S3 port.
up() {
  for _ in $(seq 90); do
    code="$(curl -s -o /dev/null -w '%{http_code}' "$endpoint/" || true)"
    [ "$code" != 000 ] && return 0
    sleep 1
  done
  docker logs bucket
  return 1
}

# Makes the bucket with `id:secret`, as soon as the service takes it: some
# answer on their port before they can keep anything.
make_bucket() {
  for _ in $(seq 90); do
    code="$(curl -s -o /dev/null -w '%{http_code}' --aws-sigv4 "aws:amz:$region:s3" --user "$1" -X PUT "$endpoint/$bucket" || true)"
    [ "$code" = 200 ] && return 0
    sleep 1
  done
  docker logs bucket
  return 1
}

# MinIO's client, for a service that takes MinIO's admin API, as `ci`.
mc() {
  docker run --rm --network host -v "$GITHUB_ACTION_PATH:/policy:ro" \
    -e MC_HOST_ci="http://$admin@127.0.0.1:9000" \
    cgr.dev/chainguard/minio-client:latest "$@"
}

# A user that lists and reads the bucket and writes nothing - the
# credentials of a device that only reads - and one that reads and writes
# only under the prefix `prefixed/`, through MinIO's admin API.
users_through_mc() {
  mc admin user add ci efema-reader not-a-secret-either
  mc admin policy create ci efema-read /policy/read.json
  mc admin policy attach ci efema-read --user efema-reader
  mc admin user add ci efema-prefixed not-a-secret-at-all
  mc admin policy create ci efema-prefixed /policy/prefixed.json
  mc admin policy attach ci efema-prefixed --user efema-prefixed
  say EFEMA_TEST_BUCKET_READER_KEY efema-reader
  say EFEMA_TEST_BUCKET_READER_SECRET not-a-secret-either
  say EFEMA_TEST_BUCKET_PREFIXED_KEY efema-prefixed
  say EFEMA_TEST_BUCKET_PREFIXED_SECRET not-a-secret-at-all
}
