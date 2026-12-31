# Test certificates for the time of the stand: NEW_DIRECTORY NOT_BEFORE NOT_AFTER.
# The same set as lab/make-test-pki.sh of the specification makes for the host time, and
# others that have to be refused.
set -eu
umask 077
mkdir -- "$1"
cd "$1"
from=$2 until=$3

authority() {
  openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -sha256 \
    -not_before "$from" -not_after "$until" -keyout "$1.key" -out "$1.pem" \
    -subj /CN=ALA-LAB-ONLY -addext basicConstraints=critical,CA:TRUE \
    -addext keyUsage=critical,keyCertSign,cRLSign
}

# FILE NAME ROLE AUTHORITY NOT_BEFORE NOT_AFTER
certificate() {
  openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
    -keyout "$1.key" -out "$1.csr" -subj "/CN=$2"
  printf 'subjectAltName=DNS:%s\nkeyUsage=critical,digitalSignature\nextendedKeyUsage=%s\nbasicConstraints=critical,CA:FALSE\n' \
    "$2" "$3" > "$1.ext"
  openssl x509 -req -in "$1.csr" -CA "$4.pem" -CAkey "$4.key" -out "$1.pem" \
    -not_before "$5" -not_after "$6" -sha256 -extfile "$1.ext"
}

authority test-ca
authority foreign-ca
certificate edge edge.test serverAuth test-ca "$from" "$until"
certificate impostor other.test serverAuth test-ca "$from" "$until"
certificate valley valley.test clientAuth test-ca "$from" "$until"
certificate stranger stranger.test clientAuth test-ca "$from" "$until"
certificate foreign valley.test clientAuth foreign-ca "$from" "$until"
certificate expired valley.test clientAuth test-ca 20200101000000Z 20200102000000Z
rm -f ./*-ca.key ./*.srl ./*.csr ./*.ext
