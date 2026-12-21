#!/bin/sh
# Decide whether the bundled TLS cert must be reissued.
#
# Prints `renew=true` when the cert expires within RENEW_DAYS (default 30)
# or its serial is listed on the issuer's CRL, `renew=false` otherwise.
# The reason goes to stderr. Exits non-zero only when the check itself fails.
#
# Usage: scripts/check-cert.sh [cert.pem]
set -eu

cert=${1:-crates/awsim/assets/aws.qaidvoid.dev/cert.pem}
days=${RENEW_DAYS:-30}

openssl x509 -in "$cert" -noout

if ! openssl x509 -in "$cert" -noout -checkend $((days * 86400)) >/dev/null; then
  echo "cert expires within $days days" >&2
  echo "renew=true"
  exit 0
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

openssl x509 -in "$cert" -noout -serial -ext crlDistributionPoints >"$tmp/info"
serial=$(sed -n 's/^serial=//p' "$tmp/info")
crl_url=$(sed -n 's/^ *URI://p' "$tmp/info" | head -n 1)
if [ -z "$serial" ] || [ -z "$crl_url" ]; then
  echo "cert has no serial or CRL distribution point" >&2
  exit 1
fi

curl -fsSL --retry 3 -o "$tmp/crl.der" "$crl_url"
openssl crl -inform DER -in "$tmp/crl.der" -noout -text >"$tmp/crl.txt"

if grep -qix " *Serial Number: $serial" "$tmp/crl.txt"; then
  echo "cert serial $serial is revoked per $crl_url" >&2
  echo "renew=true"
  exit 0
fi

echo "cert is valid until $(openssl x509 -in "$cert" -noout -enddate | cut -d= -f2) and not revoked" >&2
echo "renew=false"
