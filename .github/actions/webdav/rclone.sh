# Go's x/net/webdav, under `rclone serve webdav`: written apart from Apache.
# It holds a name while a request on it lasts and refuses a second one with
# `423`, and answers `201` to MKCOL of a folder that is there. One login, so
# the device that only reads has a server of its own in front of the same
# folder, `--read-only`: it answers a new folder with `405`, and a file with
# `404`.

. "$GITHUB_ACTION_PATH/common.sh"

docker run -d --name share -p 127.0.0.1:8080:8080 -p 127.0.0.1:8081:8081 \
  -e FOLDER="$folder" -e WRITER="$user" -e WRITER_PASSWORD="$password" \
  --entrypoint sh rclone/rclone:latest \
  -c 'mkdir -p "/data/$FOLDER"
      rclone serve webdav /data --addr :8081 --read-only --dir-cache-time 0s --user efema-reader --pass not-a-secret-either &
      exec rclone serve webdav /data --addr :8080 --user "$WRITER" --pass "$WRITER_PASSWORD"'
url="http://127.0.0.1:8080/$folder"
reading="http://127.0.0.1:8081/$folder"
up "$url/" "$user:$password"
up "$reading/" efema-reader:not-a-secret-either
release "$(docker exec share rclone version | head -1)"

say_share "$url" "$user" "$password"
say_reader "$reading" efema-reader not-a-secret-either
