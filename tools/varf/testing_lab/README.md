# VartaDB Portable Testing Lab Deployment Package (`OD-P3-W8B-001`)

Supports **Linux**, **WSL2**, and **macOS ARM64** dedicated testing hosts independent of the development machine.

## Usage
```bash
chmod +x tools/varf/testing_lab/deploy_testing_lab.sh
./tools/varf/testing_lab/deploy_testing_lab.sh ST-02   # 60-minute uninterrupted
./tools/varf/testing_lab/deploy_testing_lab.sh ST-03   # 6-hour uninterrupted
./tools/varf/testing_lab/deploy_testing_lab.sh ST-04   # 24-hour uninterrupted
./tools/varf/testing_lab/deploy_testing_lab.sh S08     # 1,000,000-document encrypted soak
```

## Safety & Governance
- Enforces `VARTA_MIN_FREE_KB` (default 5 GiB) disk safety preflight before starting.
- Records exact `PINNED_SHA`, `OS`, `ARCH`, `run_status.txt` (`RUNNING` / `INTERRUPTED` / `COMPLETED`), `metrics.jsonl`, and `SHA256SUMS`.
- Never provisions paid infrastructure or deletes unrelated user files.
