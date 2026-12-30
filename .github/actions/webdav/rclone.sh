# Go's x/net/webdav, under `rclone serve webdav`: written apart from Apache.
# It holds a name while a request on it lasts and refuses a second one with
# `423`, and answers `201` to MKCOL of a folder that is there. One login.

. "$GITHUB_ACTION_PATH/common.sh"

docker run -d --name share -p 127.0.0.1:8080:8080 \
  -e FOLDER="$folder" -e WRITER="$user" -e WRITER_PASSWORD="$password" \
  --entrypoint sh rclone/rclone:latest \
  -c 'mkdir -p "/data/$FOLDER" && exec rclone serve webdav /data --addr :8080 --user "$WRITER" --pass "$WRITER_PASSWORD"'
url="http://127.0.0.1:8080/$folder"
up "$url/" "$user:$password"
release "$(docker exec share rclone version | head -1)"

say_share "$url" "$user" "$password"
say_reader
