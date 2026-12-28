#!/usr/bin/env bash
set -euo pipefail

# Experimental VartaDB readiness/healthcheck script.
VARTA_HEALTH_URL="${VARTA_HEALTH_URL:-http://127.0.0.1:7474/healthz}"

if command -v curl >/dev/null 2>&1; then
  curl --fail --silent --show-error --max-time 3 "${VARTA_HEALTH_URL}" >/dev/null
  echo "OK: VartaDB healthcheck passed (${VARTA_HEALTH_URL})"
  exit 0
fi

echo "ERROR: curl not found for healthcheck" >&2
exit 1
