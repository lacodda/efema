# MinIO, built from its source by Chainguard - MinIO itself publishes no
# images any more. Root inside the container: the image's own user cannot
# create the data directory. Its STS hands out temporary credentials to the
# bucket when asked with the first key.

. "$GITHUB_ACTION_PATH/common.sh"

key=efema-ci
secret=not-a-secret-a-throwaway-minio
admin="$key:$secret"

docker run -d --name bucket -u 0 -p 127.0.0.1:9000:9000 \
  -e MINIO_ROOT_USER="$key" -e MINIO_ROOT_PASSWORD="$secret" -e MINIO_DOMAIN="$domain" \
  cgr.dev/chainguard/minio:latest server /data
up
release "$(docker exec bucket minio --version | head -1)"
make_bucket "$admin"
users_through_mc

say_bucket honoured
say EFEMA_TEST_BUCKET_KEY "$key"
say EFEMA_TEST_BUCKET_SECRET "$secret"
say EFEMA_TEST_BUCKET_STS "$endpoint"
