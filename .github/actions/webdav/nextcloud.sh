# Nextcloud as its own image runs it, on PostgreSQL: sabre/dav in front of a
# storage layer that keeps every file in a database too. A login of an app
# password, as an app is given one, and the same folder shared with a second
# user who may only read it - who finds it at an address of their own.

. "$GITHUB_ACTION_PATH/common.sh"

reader=efema-reader
account=not-a-secret-of-an-account
dav=http://127.0.0.1:8080/remote.php/dav/files

docker network create share
docker run -d --name share-db --network share \
  -e POSTGRES_USER=nextcloud -e POSTGRES_PASSWORD="$account" -e POSTGRES_DB=nextcloud \
  postgres:17-alpine
docker run -d --name share --network share -p 127.0.0.1:8080:80 \
  -e POSTGRES_HOST=share-db -e POSTGRES_DB=nextcloud \
  -e POSTGRES_USER=nextcloud -e POSTGRES_PASSWORD="$account" \
  -e NEXTCLOUD_ADMIN_USER=admin -e NEXTCLOUD_ADMIN_PASSWORD="$account" \
  -e NEXTCLOUD_TRUSTED_DOMAINS="127.0.0.1" \
  nextcloud:apache

installed() {
  curl -s http://127.0.0.1:8080/status.php | grep -q '"installed":true'
}
for _ in $(seq 240); do
  installed && break
  sleep 1
done
installed || { docker logs share 2>&1 | tail -50; exit 1; }

occ() {
  docker exec -u www-data -e OC_PASS="$account" -e NC_PASS="$account" share php occ "$@"
}
release "$(occ --version)"
# Off for the tests alone: passwords that everyone may read, and a login
# tried with a wrong one again and again.
occ app:disable password_policy
occ config:system:set auth.bruteforce.protection.enabled --value=false --type=boolean
occ user:add --password-from-env "$user"
occ user:add --password-from-env "$reader"
# An app password for each, of the last line of what it says.
token="$(occ user:auth-tokens:add --password-from-env "$user" | tail -1)"
reader_token="$(occ user:auth-tokens:add --password-from-env "$reader" | tail -1)"

url="$dav/$user/$folder"
up "$dav/$user/" "$user:$token"
curl -sf -u "$user:$token" -X MKCOL "$url/"
# Shared for reading: permission 1 of Nextcloud's.
curl -sf -o /dev/null -u "$user:$token" -H 'OCS-APIRequest: true' \
  -d "path=/$folder" -d shareType=0 -d "shareWith=$reader" -d permissions=1 \
  http://127.0.0.1:8080/ocs/v2.php/apps/files_sharing/api/v1/shares
up "$dav/$reader/$folder/" "$reader:$reader_token"

say_share "$url" "$user" "$token"
say_reader "$dav/$reader/$folder" "$reader" "$reader_token"
