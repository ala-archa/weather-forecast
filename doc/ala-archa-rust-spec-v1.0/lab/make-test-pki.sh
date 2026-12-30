#!/bin/sh
# Local integration tests only. Output directory must not exist.
set -eu
umask 077
test "$#" = 1 || { echo "Usage: $0 NEW_DIRECTORY" >&2; exit 2; }
mkdir -- "$1"
cd "$1"
openssl req -x509 -newkey rsa:2048 -nodes -sha256 -days 3 -keyout test-ca.key -out test-ca.pem -subj /CN=ALA-LAB-ONLY -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign
for name in edge valley stranger; do
  if test "$name" = edge; then role=serverAuth; else role=clientAuth; fi
  openssl req -new -newkey rsa:2048 -nodes -keyout "$name.key" -out "$name.csr" -subj "/CN=$name.test"
  printf 'subjectAltName=DNS:%s.test\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=%s\nbasicConstraints=critical,CA:FALSE\n' "$name" "$role" > "$name.ext"
  openssl x509 -req -in "$name.csr" -CA test-ca.pem -CAkey test-ca.key -CAcreateserial -out "$name.pem" -days 2 -sha256 -extfile "$name.ext"
  openssl verify -verify_hostname "$name.test" -CAfile test-ca.pem "$name.pem"
done
rm -f test-ca.key test-ca.srl ./*.csr ./*.ext
