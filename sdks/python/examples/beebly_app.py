"""Mini aplikasi Python CRUD tabel `User` untuk database BEEBLY di VartaDB.

Menjalankan server VartaDB terlebih dahulu (lihat petunjuk di output/tutorial), lalu jalankan:
    python3 sdks/python/examples/beebly_app.py
"""

from __future__ import annotations

import os
import sys
import urllib.error
from pathlib import Path

# Pastikan package `vartadb` di `sdks/python` dapat di-import langsung tanpa pip install.
SDK_ROOT = Path(__file__).resolve().parents[1]
if str(SDK_ROOT) not in sys.path:
    sys.path.insert(0, str(SDK_ROOT))

from vartadb import VartaClient, VartaError  # noqa: E402


VARTADB_URL = os.environ.get("VARTADB_URL", "https://127.0.0.1:7443")
VARTADB_CA_CERT = os.environ.get("VARTADB_CA_CERT", "/tmp/beebly/tls.crt")
VARTADB_USER = os.environ.get("VARTADB_USER", "admin")
VARTADB_PASSWORD_FILE = os.environ.get("VARTADB_PASSWORD_FILE", "/tmp/beebly/owner.pw")


def load_password() -> str:
    env_pw = os.environ.get("VARTADB_PASSWORD")
    if env_pw:
        return env_pw
    pw_path = Path(VARTADB_PASSWORD_FILE)
    if pw_path.exists():
        return pw_path.read_text(encoding="utf-8").strip()
    return input("Password VartaDB: ").strip()


def ensure_user_table(client: VartaClient) -> None:
    """Membuat koleksi `User` dan index pada `id` jika belum ada."""
    try:
        client.query("create collection User")
        print("[BEEBLY] Koleksi 'User' berhasil dibuat.")
    except VartaError as err:
        if err.code != "ALREADY_EXISTS":
            raise

    try:
        client.query("create index User.id")
    except VartaError as err:
        if err.code != "ALREADY_EXISTS":
            raise


def prompt_int(label: str) -> int:
    while True:
        raw = input(label).strip()
        try:
            return int(raw)
        except ValueError:
            print("Input harus berupa angka (numerik). Silakan coba lagi.")


def tambah_data(client: VartaClient) -> None:
    print("\n--- Tambah Data User ---")
    user_id = prompt_int("ID (numerik, Primary Key): ")
    name = input("Name    : ").strip()
    address = input("Address : ").strip()

    if not name or not address:
        print("Gagal: Name dan Address tidak boleh kosong.")
        return

    try:
        resp = client.query(
            'User.insert({"_id": $pk, "id": $id, "name": $name, "address": $address})',
            params={
                "pk": str(user_id),
                "id": user_id,
                "name": name,
                "address": address,
            },
        )
        print(f"Berhasil menambah data (affected={resp.get('affected', 1)}).")
    except VartaError as err:
        if err.code == "ALREADY_EXISTS":
            print(f"Gagal: User dengan ID {user_id} sudah ada (Primary Key duplikat).")
        else:
            print(f"Error VartaDB [{err.code}]: {err.message}")


def edit_data(client: VartaClient) -> None:
    print("\n--- Edit Data User ---")
    user_id = prompt_int("Masukkan ID User yang akan diedit: ")
    name = input("Name baru    : ").strip()
    address = input("Address baru : ").strip()

    if not name or not address:
        print("Gagal: Name dan Address baru tidak boleh kosong.")
        return

    try:
        resp = client.query(
            'User.where(id == $id).update({"name": $name, "address": $address})',
            params={"id": user_id, "name": name, "address": address},
        )
        affected = resp.get("affected", 0)
        if affected == 0:
            print(f"User dengan ID {user_id} tidak ditemukan.")
        else:
            print(f"Berhasil memperbarui {affected} data User (ID={user_id}).")
    except VartaError as err:
        print(f"Error VartaDB [{err.code}]: {err.message}")


def delete_data(client: VartaClient) -> None:
    print("\n--- Delete Data User ---")
    user_id = prompt_int("Masukkan ID User yang akan dihapus: ")

    try:
        resp = client.query(
            "User.where(id == $id).delete()",
            params={"id": user_id},
        )
        affected = resp.get("affected", 0)
        if affected == 0:
            print(f"User dengan ID {user_id} tidak ditemukan.")
        else:
            print(f"Berhasil menghapus {affected} data User (ID={user_id}).")
    except VartaError as err:
        print(f"Error VartaDB [{err.code}]: {err.message}")


def print_user_table(rows: list[dict]) -> None:
    print(f"{'ID':<8} | {'Name':<25} | {'Address'}")
    print("-" * 60)
    for r in rows:
        print(f"{str(r.get('id', '')):<8} | {str(r.get('name', '')):<25} | {r.get('address', '')}")


def lihat_data(client: VartaClient) -> None:
    print("\n--- Daftar Data User (BEEBLY) ---")
    raw_start = input("Mulai dari ID [default 1]: ").strip()
    try:
        start_id = int(raw_start) if raw_start else 1
    except ValueError:
        print("Input ID harus berupa angka.")
        return

    try:
        resp = client.query(
            "User.where(id >= $lo and id <= $hi).select(id, name, address).sort(id asc).limit(50)",
            params={"lo": start_id, "hi": start_id + 49_999},
        )
        rows = resp.get("rows", [])
        if not rows:
            print("(Tidak ada data User pada rentang tersebut)")
            return
        print(f"Menampilkan {len(rows)} data (maks 50 per tampilan):")
        print_user_table(rows)
    except VartaError as err:
        print(f"Error VartaDB [{err.code}]: {err.message}")


def cari_data(client: VartaClient) -> None:
    print("\n--- Cari Data User (Keyword) ---")
    keyword = input("Masukkan keyword pencarian: ").strip()
    if not keyword:
        print("Gagal: Keyword pencarian tidak boleh kosong.")
        return

    kw = keyword.lower()
    matched: list[dict] = []
    window = 50_000
    lo = 1
    empty_windows = 0

    try:
        while empty_windows < 2:
            hi = lo + window - 1
            resp = client.query(
                "User.where(id >= $lo and id <= $hi).select(id, name, address).sort(id asc)",
                params={"lo": lo, "hi": hi},
            )
            rows = resp.get("rows", [])
            if not rows:
                empty_windows += 1
            else:
                empty_windows = 0
                for r in rows:
                    if any(kw in str(val).lower() for val in r.values()):
                        matched.append(r)
            lo = hi + 1

        if not matched:
            print(f"(Tidak ada data User yang cocok dengan keyword '{keyword}')")
            return
        print(f"Ditemukan {len(matched)} data yang cocok (menampilkan maks 50):")
        print_user_table(matched[:50])
    except VartaError as err:
        print(f"Error VartaDB [{err.code}]: {err.message}")


def main() -> None:
    ca_path = VARTADB_CA_CERT if Path(VARTADB_CA_CERT).exists() else None
    if VARTADB_URL.startswith("https://") and ca_path is None:
        print(
            f"[Peringatan] File sertifikat TLS '{VARTADB_CA_CERT}' tidak ditemukan; "
            "koneksi HTTPS self-signed mungkin ditolak. Set VARTADB_CA_CERT jika perlu."
        )

    client = VartaClient(VARTADB_URL, ca_cert_path=ca_path)

    password = load_password()
    try:
        client.login(VARTADB_USER, password)
    except urllib.error.URLError as err:
        print(f"Gagal terhubung ke VartaDB di {VARTADB_URL}: {err.reason}")
        print("Pastikan server VartaDB sudah berjalan ('vartadb serve') dan alamat/sertifikat TLS sesuai.")
        sys.exit(1)
    except VartaError as err:
        print(f"Gagal login ke VartaDB [{err.code}]: {err.message}")
        sys.exit(1)

    print(f"Terhubung ke VartaDB (Database: BEEBLY) di {VARTADB_URL}")

    try:
        ensure_user_table(client)
        while True:
            print("\n=== MENU BEEBLY :: User ===")
            print("1. Tambah Data")
            print("2. Edit Data")
            print("3. Delete Data")
            print("4. Lihat Data")
            print("5. Cari Data (Keyword)")
            print("0. Keluar")
            pilihan = input("Pilih menu [0-5]: ").strip()

            if pilihan == "1":
                tambah_data(client)
            elif pilihan == "2":
                edit_data(client)
            elif pilihan == "3":
                delete_data(client)
            elif pilihan == "4":
                lihat_data(client)
            elif pilihan == "5":
                cari_data(client)
            elif pilihan == "0":
                print("Keluar dari aplikasi BEEBLY.")
                break
            else:
                print("Pilihan tidak valid.")
    finally:
        try:
            client.logout()
        except VartaError:
            pass


if __name__ == "__main__":
    main()
