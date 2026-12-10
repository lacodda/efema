#!/bin/sh
# Makes the certificates the check is served with, in the directory given:
#
#   authority.pem  an authority, for the device to trust
#   trusted        a certificate of it for localhost
#   misnamed       a certificate of it for another name
#   unknown        a certificate for localhost, of an authority nobody installs
#
# Each lasts a month and is worth nothing anywhere else; the keys lie beside
# them in the open.
set -eu

out="${1:?usage: certs.sh <directory>}"
mkdir -p "$out"
cd "$out"

authority() { # <name> <common name>
    cat > "$1.cnf" <<CNF
[req]
distinguished_name = name
x509_extensions = authority
prompt = no
[name]
CN = $2
[authority]
basicConstraints = critical, CA:TRUE
keyUsage = critical, keyCertSign, cRLSign
subjectKeyIdentifier = hash
CNF
    openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 30 -config "$1.cnf" -keyout "$1.key" -out "$1.pem" 2>/dev/null
}

server() { # <name> <authority> <host>
    cat > "$1.cnf" <<CNF
[req]
distinguished_name = name
prompt = no
[name]
CN = $3
[server]
basicConstraints = critical, CA:FALSE
keyUsage = critical, digitalSignature, keyEncipherment
extendedKeyUsage = serverAuth
subjectAltName = DNS:$3
CNF
    openssl req -new -newkey rsa:2048 -nodes -sha256 -config "$1.cnf" -keyout "$1.key" -out "$1.csr" 2>/dev/null
    openssl x509 -req -sha256 -days 30 -in "$1.csr" -CA "$2.pem" -CAkey "$2.key" -CAcreateserial \
        -extfile "$1.cnf" -extensions server -out "$1.pem" 2>/dev/null
}

authority authority "efema check authority"
authority stranger "efema check stranger"
server trusted authority localhost
server misnamed authority elsewhere.example.com
server unknown stranger localhost
rm -f ./*.cnf ./*.csr ./*.srl stranger.key authority.key
