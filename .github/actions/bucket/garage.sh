# Garage, one node. It takes `If-None-Match: *` on a write and writes
# anyway, so the bucket refuses to write there: the run says `ignored`, and
# the tests hold the bucket to that. Garage publishes no tag that follows its
# newest release, so the newest one is looked up. Its keys are its own form
# (`GK` and 24 hex digits, a secret of 64), imported rather than made.

. "$GITHUB_ACTION_PATH/common.sh"

key=GK00000000000000000000e1ce
secret=0000000000000000000000000000000000000000000000000000000000e1ce5e

version="$(curl -fsS 'https://hub.docker.com/v2/repositories/dxflrs/garage/tags?page_size=100&name=v' |
  jq -r '.results[].name' | grep -E '^v[0-9]+\.[0-9]+\.[0-9]+$' | sort -V | tail -1)"
test -n "$version"

cat > "$RUNNER_TEMP/garage.toml" <<TOML
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"
db_engine = "sqlite"
replication_factor = 1
rpc_bind_addr = "[::]:3901"
rpc_public_addr = "127.0.0.1:3901"
rpc_secret = "0000000000000000000000000000000000000000000000000000000000000001"

[s3_api]
s3_region = "$region"
api_bind_addr = "[::]:3900"
root_domain = ".s3.garage.localhost"
TOML

docker run -d --name bucket -p 127.0.0.1:9000:3900 \
  -v "$RUNNER_TEMP/garage.toml:/etc/garage.toml:ro" "dxflrs/garage:$version"
up
release "$version"

garage() {
  docker exec bucket /garage "$@"
}
node="$(garage node id -q | cut -d@ -f1)"
garage layout assign -z dc1 -c 1G "$node"
garage layout apply --version 1
garage bucket create "$bucket"
garage key import --yes -n efema-ci "$key" "$secret"
garage bucket allow --read --write --owner "$bucket" --key efema-ci

say_bucket ignored
say EFEMA_TEST_BUCKET_KEY "$key"
say EFEMA_TEST_BUCKET_SECRET "$secret"
say EFEMA_TEST_BUCKET_STS ""
