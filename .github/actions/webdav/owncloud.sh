# ownCloud Infinite Scale: a server of its own in Go that keeps a tree of
# nodes on a disk, apart from both ownCloud 10 and Nextcloud. It takes a user
# and a password only when told to (PROXY_ENABLE_BASIC_AUTH). Its address has
# to be `https://`; what stands in front of it here is plain HTTP on this
# machine, so its gateway is told the address it is reached at. One login.

. "$GITHUB_ACTION_PATH/common.sh"

docker run -d --name share -p 127.0.0.1:9200:9200 \
  -e OCIS_INSECURE=true -e OCIS_LOG_LEVEL=error \
  -e OCIS_URL=https://127.0.0.1:9200 -e PROXY_TLS=false \
  -e GATEWAY_FRONTEND_PUBLIC_URL=http://127.0.0.1:9200 \
  -e PROXY_ENABLE_BASIC_AUTH=true -e IDM_ADMIN_PASSWORD="$password" \
  --entrypoint sh owncloud/ocis:latest -c 'ocis init || true; exec ocis server'
dav=http://127.0.0.1:9200/remote.php/webdav
up "$dav/" "admin:$password"
release "$(docker exec share ocis version --skip-services | head -1)"
curl -sf -u "admin:$password" -X MKCOL "$dav/$folder/"

say_share "$dav/$folder" admin "$password"
say_reader
