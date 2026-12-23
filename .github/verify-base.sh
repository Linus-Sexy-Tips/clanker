#!/usr/bin/env bash
set -euo pipefail
base=$(awk '/^FROM gcr.io\/distroless\// {print $2}' Containerfile.fluxer)
test "$base" = "$(awk '/^FROM gcr.io\/distroless\// {print $2}' Containerfile.matrix)"
[[ $base =~ ^gcr\.io/distroless/cc-debian13:nonroot@sha256:[0-9a-f]{64}$ ]]
cosign verify "${base/:nonroot@/@}" --certificate-oidc-issuer https://accounts.google.com \
  --certificate-identity keyless@distroless.iam.gserviceaccount.com >/dev/null
