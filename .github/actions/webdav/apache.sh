# Apache as many a NAS and hosted drive runs it: mod_dav on its file system,
# Basic authentication, and a `<Limit>` that lets a second user read and not
# write. The folder the tests write under is made here, as a share's owner
# makes the folder they hand out.

. "$GITHUB_ACTION_PATH/common.sh"

reader=efema-reader
reader_password=not-a-secret-either

mkdir -p "$RUNNER_TEMP/webdav"
cat > "$RUNNER_TEMP/webdav/dav.conf" <<CONF
ServerRoot "/usr/local/apache2"
Listen 80
LoadModule mpm_event_module modules/mod_mpm_event.so
LoadModule authn_file_module modules/mod_authn_file.so
LoadModule authn_core_module modules/mod_authn_core.so
LoadModule authz_user_module modules/mod_authz_user.so
LoadModule authz_core_module modules/mod_authz_core.so
LoadModule auth_basic_module modules/mod_auth_basic.so
LoadModule mime_module modules/mod_mime.so
LoadModule log_config_module modules/mod_log_config.so
LoadModule unixd_module modules/mod_unixd.so
LoadModule dav_module modules/mod_dav.so
LoadModule dav_fs_module modules/mod_dav_fs.so
LoadModule dav_lock_module modules/mod_dav_lock.so
User daemon
Group daemon
ServerName localhost
ErrorLog /proc/self/fd/2
LogFormat "%h %u \"%r\" %>s %b" common
CustomLog /proc/self/fd/1 common
DavLockDB /usr/local/apache2/var/DavLock
DocumentRoot "/dav"
<Directory "/dav">
    Dav On
    AuthType Basic
    AuthName "efema test"
    AuthUserFile /usr/local/apache2/conf/users
    <Limit GET HEAD OPTIONS PROPFIND>
        Require user $user $reader
    </Limit>
    <LimitExcept GET HEAD OPTIONS PROPFIND>
        Require user $user
    </LimitExcept>
</Directory>
CONF
cat > "$RUNNER_TEMP/webdav/start.sh" <<'START'
set -e
mkdir -p "/dav/$FOLDER" /usr/local/apache2/var
chown -R daemon:daemon /dav /usr/local/apache2/var
htpasswd -bc /usr/local/apache2/conf/users "$WRITER" "$WRITER_PASSWORD"
htpasswd -b /usr/local/apache2/conf/users "$READER" "$READER_PASSWORD"
exec httpd -f /usr/local/apache2/conf/dav.conf -DFOREGROUND
START
docker run -d --name share -p 127.0.0.1:8080:80 \
  -e FOLDER="$folder" \
  -e WRITER="$user" -e WRITER_PASSWORD="$password" \
  -e READER="$reader" -e READER_PASSWORD="$reader_password" \
  -v "$RUNNER_TEMP/webdav/dav.conf:/usr/local/apache2/conf/dav.conf:ro" \
  -v "$RUNNER_TEMP/webdav/start.sh:/start.sh:ro" \
  httpd:2.4 sh /start.sh
url="http://127.0.0.1:8080/$folder"
up "$url/" "$user:$password"
release "$(docker exec share httpd -v | head -1)"

say_share "$url" "$user" "$password"
say_reader "$url" "$reader" "$reader_password"
