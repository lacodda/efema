# RustFS, written apart from MinIO in Rust and taking MinIO's admin API, so
# its users and policies are made as MinIO's are. Its STS hands out
# temporary credentials to the bucket when asked with the first key.

. "$GITHUB_ACTION_PATH/common.sh"

key=efema-ci
secret=not-a-secret-a-throwaway-rustfs
admin="$key:$secret"

docker run -d --name bucket -p 127.0.0.1:9000:9000 \
  -e RUSTFS_ACCESS_KEY="$key" -e RUSTFS_SECRET_KEY="$secret" -e RUSTFS_SERVER_DOMAINS="$domain" \
  rustfs/rustfs:latest /data
up
release "$(docker exec bucket rustfs --version | head -1)"
make_bucket "$admin"
users_through_mc

say_bucket honoured
say EFEMA_TEST_BUCKET_KEY "$key"
say EFEMA_TEST_BUCKET_SECRET "$secret"
say EFEMA_TEST_BUCKET_STS "$endpoint"
