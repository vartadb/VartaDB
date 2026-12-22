#!/usr/bin/env bash
set -euo pipefail

# Experimental VartaDB backup & restore verification script.
# Requires `varta` CLI in PATH and an isolated temporary verification directory.

DATA_DIR="${1:-/var/lib/vartadb}"
WORK_DIR="$(mktemp -d)"
trap 'rm -rf "${WORK_DIR}"' EXIT

BACKUP_DIR="${WORK_DIR}/backup"
RESTORE_DIR="${WORK_DIR}/restore"
mkdir -p "${BACKUP_DIR}" "${RESTORE_DIR}"

if ! command -v varta >/dev/null 2>&1; then
  echo "ERROR: 'varta' CLI not found in PATH" >&2
  exit 1
fi

echo "[1/3] Creating backup from ${DATA_DIR} -> ${BACKUP_DIR}"
varta backup --data-dir "${DATA_DIR}" --out "${BACKUP_DIR}"

echo "[2/3] Restoring backup into isolated ${RESTORE_DIR}"
varta restore --backup-dir "${BACKUP_DIR}" --data-dir "${RESTORE_DIR}"

echo "[3/3] Verifying restored manifest & audit chain"
varta verify --data-dir "${RESTORE_DIR}"

echo "OK: backup/restore verification succeeded"
