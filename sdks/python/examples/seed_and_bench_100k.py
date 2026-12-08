"""Seeder 100.000 data random `User` + benchmark kecepatan untuk BEEBLY (VartaDB).

Jalankan server VartaDB terlebih dahulu, lalu jalankan:
    python3 sdks/python/examples/seed_and_bench_100k.py
"""

from __future__ import annotations

import argparse
import os
import random
import sys
import time
import urllib.error
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import List

SDK_ROOT = Path(__file__).resolve().parents[1]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from vartadb import VartaClient, VartaError  # noqa: E402


VARTADB_URL = os.environ.get("VARTADB_URL", "https://127.0.0.1:7443")
VARTADB_CA_CERT = os.environ.get("VARTADB_CA_CERT", "/tmp/beebly/tls.crt")
VARTADB_USER = os.environ.get("VARTADB_USER", "admin")
VARTADB_PASSWORD_FILE = os.environ.get("VARTADB_PASSWORD_FILE", "/tmp/beebly/owner.pw")

FIRST_NAMES = [
    "Adi", "Ayu", "Budi", "Citra", "Dian", "Eka", "Fajar", "Gita",
    "Hendra", "Indah", "Joko", "Kartika", "Lestari", "Made", "Nadia",
    "Oka", "Putri", "Rizky", "Sari", "Tari", "Umar", "Vina", "Wahyu", "Yusuf",
]
LAST_NAMES = [
    "Pratama", "Saputra", "Wijaya", "Kusuma", "Santoso", "Hidayat",
    "Nugroho", "Permata", "Setiawan", "Utami", "Laksmana", "Mahendra",
]
STREETS = [
    "Jl. Sudirman", "Jl. Thamrin", "Jl. Merdeka", "Jl. Gatot Subroto",
    "Jl. Diponegoro", "Jl. Ahmad Yani", "Jl. Asia Afrika", "Jl. Malioboro",
]
CITIES = [
    "Jakarta", "Bandung", "Surabaya", "Yogyakarta", "Semarang",
    "Medan", "Denpasar", "Makassar", "Balikpapan", "Malang",
]


def load_password() -> str:
    env_pw = os.environ.get("VARTADB_PASSWORD")
    if env_pw:
        return env_pw
    pw_path = Path(VARTADB_PASSWORD_FILE)
    if pw_path.exists():
        return pw_path.read_text(encoding="utf-8").strip()
    return input("Password VartaDB: ").strip()


def percentile_ms(samples: List[float], pct: float) -> float:
    if not samples:
        return 0.0
    s = sorted(samples)
    idx = min(int(len(s) * pct), len(s) - 1)
    return s[idx]


def make_client(ca_path: str | None, password: str) -> VartaClient:
    c = VartaClient(VARTADB_URL, ca_cert_path=ca_path)
    c.login(VARTADB_USER, password)
    return c


def ensure_user_table(client: VartaClient) -> None:
    for vql in ("create collection User", "create index User.id"):
        try:
            client.query(vql)
        except VartaError as err:
            if err.code != "ALREADY_EXISTS":
                raise


def seed_batch(
    ca_path: str | None,
    password: str,
    ids: List[int],
    batch_size: int,
    seed: int,
) -> int:
    rng = random.Random(seed)
    client = make_client(ca_path, password)
    inserted = 0
    try:
        for offset in range(0, len(ids), batch_size):
            chunk = ids[offset : offset + batch_size]
            txn_id = client.begin_transaction()
            try:
                for uid in chunk:
                    name = f"{rng.choice(FIRST_NAMES)} {rng.choice(LAST_NAMES)}"
                    address = f"{rng.choice(STREETS)} No. {rng.randint(1, 250)}, {rng.choice(CITIES)}"
                    client.txn_query(
                        txn_id,
                        'User.insert({"_id": $pk, "id": $id, "name": $name, "address": $address})',
                        params={
                            "pk": str(uid),
                            "id": uid,
                            "name": name,
                            "address": address,
                        },
                    )
                client.commit_transaction(txn_id)
                inserted += len(chunk)
            except Exception:
                try:
                    client.rollback_transaction(txn_id)
                except Exception:
                    pass
                raise
    finally:
        try:
            client.logout()
        except Exception:
            pass
    return inserted


def run_benchmark(
    client: VartaClient, start_id: int, total_rows: int
) -> None:
    rng = random.Random(42)
    end_id = start_id + total_rows - 1

    # 1. Primary Key lookup: User.get($pk)
    pk_lats: List[float] = []
    t0 = time.perf_counter()
    for _ in range(200):
        uid = rng.randint(start_id, end_id)
        s = time.perf_counter()
        resp = client.query("User.get($pk)", params={"pk": str(uid)})
        pk_lats.append((time.perf_counter() - s) * 1000.0)
        assert resp.get("total_rows", 0) == 1
    dt = time.perf_counter() - t0
    print(
        f"[BENCH] PK Lookup (User.get, 200x): {200/dt:.1f} ops/s | "
        f"p50={percentile_ms(pk_lats, 0.50):.2f} ms | p99={percentile_ms(pk_lats, 0.99):.2f} ms"
    )

    # 2. Indexed lookup: User.where(id == $id)
    idx_lats: List[float] = []
    t0 = time.perf_counter()
    for _ in range(200):
        uid = rng.randint(start_id, end_id)
        s = time.perf_counter()
        resp = client.query("User.where(id == $id)", params={"id": uid})
        idx_lats.append((time.perf_counter() - s) * 1000.0)
        assert resp.get("total_rows", 0) == 1
    dt = time.perf_counter() - t0
    print(
        f"[BENCH] Index Lookup (where id ==, 200x): {200/dt:.1f} ops/s | "
        f"p50={percentile_ms(idx_lats, 0.50):.2f} ms | p99={percentile_ms(idx_lats, 0.99):.2f} ms"
    )

    # 3. Indexed range scan (100 rows)
    rng_lats: List[float] = []
    t0 = time.perf_counter()
    for _ in range(50):
        lo = rng.randint(start_id, max(start_id, end_id - 100))
        hi = lo + 99
        s = time.perf_counter()
        resp = client.query(
            "User.where(id >= $lo and id <= $hi).limit(100)",
            params={"lo": lo, "hi": hi},
        )
        rng_lats.append((time.perf_counter() - s) * 1000.0)
        assert resp.get("total_rows", 0) == 100
    dt = time.perf_counter() - t0
    print(
        f"[BENCH] Range Scan 100 rows (50x): {50/dt:.1f} ops/s | "
        f"p50={percentile_ms(rng_lats, 0.50):.2f} ms | p99={percentile_ms(rng_lats, 0.99):.2f} ms"
    )

    # 4. Single-record Update
    upd_lats: List[float] = []
    t0 = time.perf_counter()
    for i in range(50):
        uid = rng.randint(start_id, end_id)
        s = time.perf_counter()
        resp = client.query(
            'User.where(id == $id).update({"address": $addr})',
            params={"id": uid, "addr": f"Jl. Benchmark No. {i}, Jakarta"},
        )
        upd_lats.append((time.perf_counter() - s) * 1000.0)
        assert resp.get("affected", 0) == 1
    dt = time.perf_counter() - t0
    print(
        f"[BENCH] Indexed Update (50x): {50/dt:.1f} ops/s | "
        f"p50={percentile_ms(upd_lats, 0.50):.2f} ms | p99={percentile_ms(upd_lats, 0.99):.2f} ms"
    )


def detect_next_id(client: VartaClient) -> int:
    max_id = 0
    lo = 1
    window = 50_000
    empty_windows = 0
    while empty_windows < 2:
        hi = lo + window - 1
        resp = client.query(
            "User.where(id >= $lo and id <= $hi).select(id)",
            params={"lo": lo, "hi": hi},
        )
        rows = resp.get("rows", [])
        if not rows:
            empty_windows += 1
        else:
            empty_windows = 0
            for r in rows:
                val = r.get("id")
                if isinstance(val, int) and val > max_id:
                    max_id = val
        lo = hi + 1
    return max_id + 1


def main() -> None:
    parser = argparse.ArgumentParser(description="Seed 100k random User rows & benchmark")
    parser.add_argument("--count", type=int, default=100_000, help="Jumlah data dummy")
    parser.add_argument(
        "--start-id",
        type=int,
        default=None,
        help="ID awal (otomatis max(id)+1 jika tidak diisi)",
    )
    parser.add_argument("--batch-size", type=int, default=250, help="Jumlah insert per transaksi")
    parser.add_argument("--workers", type=int, default=4, help="Jumlah thread paralel")
    args = parser.parse_args()

    ca_path = VARTADB_CA_CERT if Path(VARTADB_CA_CERT).exists() else None
    password = load_password()

    try:
        client = make_client(ca_path, password)
    except (urllib.error.URLError, VartaError) as err:
        print(f"Gagal terhubung ke VartaDB di {VARTADB_URL}: {err}")
        sys.exit(1)

    try:
        ensure_user_table(client)
        start_id = args.start_id if args.start_id is not None else detect_next_id(client)
        all_ids = list(range(start_id, start_id + args.count))
        chunk_per_worker = max(1, (len(all_ids) + args.workers - 1) // args.workers)
        worker_slices = [
            all_ids[i : i + chunk_per_worker]
            for i in range(0, len(all_ids), chunk_per_worker)
        ]

        print(
            f"Menyisipkan {args.count:,} data User random "
            f"(batch={args.batch_size}/txn, workers={args.workers})..."
        )
        t_start = time.perf_counter()
        total_inserted = 0
        with ThreadPoolExecutor(max_workers=args.workers) as pool:
            futures = [
                pool.submit(seed_batch, ca_path, password, sl, args.batch_size, 1000 + idx)
                for idx, sl in enumerate(worker_slices)
            ]
            for fut in as_completed(futures):
                total_inserted += fut.result()
        elapsed = time.perf_counter() - t_start
        print(
            f"Selesai insert {total_inserted:,} data dalam {elapsed:.2f} detik "
            f"({total_inserted / elapsed:.0f} rows/s)."
        )

        print("\nMenjalankan benchmark kecepatan query...")
        run_benchmark(client, start_id, args.count)
    finally:
        try:
            client.logout()
        except Exception:
            pass


if __name__ == "__main__":
    main()
