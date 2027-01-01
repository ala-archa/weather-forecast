#!/bin/sh
# Makes a CA of the project and certificates of both nodes in a new directory. The names go
# into `link.url` of the valley and `sync.client_san` of the hut.
#   sh make-pki.sh <new directory> <name of the hut> <name of the valley>
# With the CA of an earlier directory only new certificates are made:
#   WEATHER_FORECAST_CA=<directory with ca.pem and ca.key> sh make-pki.sh <new directory> <hut> <valley>
set -eu
[ "$#" = 3 ] || { sed -n '4p;6p' "$0" | sed 's/^# *//' >&2; exit 2; }
umask 077
ca=${WEATHER_FORECAST_CA:-}
[ -z "$ca" ] || ca=$(cd "$ca" && pwd)
mkdir -- "$1"
cd "$1"
if [ -n "$ca" ]; then
    cp "$ca/ca.pem" "$ca/ca.key" .
else
    openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -sha256 -days 1825 \
        -keyout ca.key -out ca.pem -subj "/CN=weather-forecast private CA" \
        -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign
fi
# <file> <name> <role>
issue() {
    openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
        -keyout "$1.key" -out "$1.csr" -subj "/CN=$2"
    printf 'subjectAltName=DNS:%s\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=%s\nbasicConstraints=critical,CA:FALSE\n' \
        "$2" "$3" > "$1.ext"
    openssl x509 -req -in "$1.csr" -CA ca.pem -CAkey ca.key -CAcreateserial -out "$1.pem" \
        -days 365 -sha256 -extfile "$1.ext"
    openssl verify -verify_hostname "$2" -CAfile ca.pem "$1.pem"
    rm "$1.csr" "$1.ext"
}
issue edge "$2" serverAuth
issue server "$3" clientAuth
rm -f ca.srl
