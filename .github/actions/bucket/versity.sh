# Versity's gateway: S3 in front of a plain directory (its posix backend),
# with its own accounts. The user that only reads and the one held to the
# prefix are granted the bucket by a bucket policy, not a policy of their
# own. No STS.

. "$GITHUB_ACTION_PATH/common.sh"

key=efema-ci
secret=not-a-secret-a-throwaway-versity

docker run -d --name bucket -p 127.0.0.1:9000:7070 \
  -e ROOT_ACCESS_KEY="$key" -e ROOT_SECRET_KEY="$secret" \
  --entrypoint sh versity/versitygw:latest \
  -c 'mkdir -p /tmp/data /tmp/iam && exec versitygw --virtual-domain '"$domain"' --iam-dir /tmp/iam posix /tmp/data'
up
release "$(docker exec bucket versitygw --version | head -1)"
make_bucket "$key:$secret"

account() {
  docker exec bucket versitygw admin -a "$key" -s "$secret" --er http://127.0.0.1:7070 \
    create-user -a "$1" -s "$2" -r user
}
account efema-reader not-a-secret-either
account efema-prefixed not-a-secret-at-all
cat > "$RUNNER_TEMP/versity-policy.json" <<POLICY
{"Version": "2012-10-17", "Statement": [
 {"Effect": "Allow", "Principal": {"AWS": ["efema-reader"]}, "Action": ["s3:GetObject", "s3:ListBucket"],
  "Resource": ["arn:aws:s3:::$bucket", "arn:aws:s3:::$bucket/*"]},
 {"Effect": "Allow", "Principal": {"AWS": ["efema-prefixed"]}, "Action": ["s3:GetObject", "s3:PutObject"],
  "Resource": ["arn:aws:s3:::$bucket/prefixed/*"]},
 {"Effect": "Allow", "Principal": {"AWS": ["efema-prefixed"]}, "Action": ["s3:ListBucket"],
  "Resource": ["arn:aws:s3:::$bucket"], "Condition": {"StringLike": {"s3:prefix": ["prefixed/*"]}}}]}
POLICY
code="$(curl -s -o "$RUNNER_TEMP/versity-policy.answer" -w '%{http_code}' --aws-sigv4 "aws:amz:$region:s3" \
  --user "$key:$secret" -X PUT --data-binary "@$RUNNER_TEMP/versity-policy.json" "$endpoint/$bucket?policy=")"
if [ "$code" != 204 ] && [ "$code" != 200 ]; then
  echo "the bucket policy was answered $code:"
  cat "$RUNNER_TEMP/versity-policy.answer"
  exit 1
fi

say_bucket honoured
say EFEMA_TEST_BUCKET_KEY "$key"
say EFEMA_TEST_BUCKET_SECRET "$secret"
say EFEMA_TEST_BUCKET_READER_KEY efema-reader
say EFEMA_TEST_BUCKET_READER_SECRET not-a-secret-either
say EFEMA_TEST_BUCKET_PREFIXED_KEY efema-prefixed
say EFEMA_TEST_BUCKET_PREFIXED_SECRET not-a-secret-at-all
say EFEMA_TEST_BUCKET_STS ""
