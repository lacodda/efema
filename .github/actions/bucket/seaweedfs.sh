# SeaweedFS's S3 gateway in front of its own master, volume and filer, with
# its identities in a file. The tests' credentials are not an admin's: an
# admin's write to a bucket that is not there makes the bucket, and the
# tests hold the bucket to refusing one. The prefix is granted as
# `bucket/prefixed/*`. No STS.

. "$GITHUB_ACTION_PATH/common.sh"

key=efema-ci
secret=not-a-secret-a-throwaway-seaweedfs

mkdir -p "$RUNNER_TEMP/seaweedfs"
cat > "$RUNNER_TEMP/seaweedfs/s3.json" <<JSON
{"identities": [
  {"name": "efema-admin", "credentials": [{"accessKey": "efema-admin", "secretKey": "not-a-secret-the-admin"}],
   "actions": ["Admin", "Read", "List", "Tagging", "Write"]},
  {"name": "$key", "credentials": [{"accessKey": "$key", "secretKey": "$secret"}],
   "actions": ["Read:$bucket", "Write:$bucket", "List:$bucket"]},
  {"name": "efema-reader", "credentials": [{"accessKey": "efema-reader", "secretKey": "not-a-secret-either"}],
   "actions": ["Read:$bucket", "List:$bucket"]},
  {"name": "efema-prefixed", "credentials": [{"accessKey": "efema-prefixed", "secretKey": "not-a-secret-at-all"}],
   "actions": ["Read:$bucket/prefixed/*", "Write:$bucket/prefixed/*", "List:$bucket/prefixed/*"]}
]}
JSON

docker run -d --name bucket -p 127.0.0.1:9000:8333 \
  -v "$RUNNER_TEMP/seaweedfs/s3.json:/etc/seaweedfs/s3.json:ro" \
  chrislusf/seaweedfs:latest server -dir=/data -s3 -s3.config=/etc/seaweedfs/s3.json \
  -s3.domainName="$domain" -volume.max=10
up
release "$(docker exec bucket weed version | head -1)"
make_bucket efema-admin:not-a-secret-the-admin

say_bucket honoured
say EFEMA_TEST_BUCKET_KEY "$key"
say EFEMA_TEST_BUCKET_SECRET "$secret"
say EFEMA_TEST_BUCKET_READER_KEY efema-reader
say EFEMA_TEST_BUCKET_READER_SECRET not-a-secret-either
say EFEMA_TEST_BUCKET_PREFIXED_KEY efema-prefixed
say EFEMA_TEST_BUCKET_PREFIXED_SECRET not-a-secret-at-all
say EFEMA_TEST_BUCKET_STS ""
