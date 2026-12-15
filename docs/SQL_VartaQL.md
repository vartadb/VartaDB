# Referensi Lengkap Sintaks SQL & VartaQL (VartaDB)

Dokumen ini merangkum seluruh sintaks **SQL (`QueryLanguage::Sql`)** dan **VartaQL (`QueryLanguage::VartaQl`, v0.4)** yang didukung oleh VartaDB beserta cara penggunaan dan format hasil eksekusinya (`QueryOutput` / output CLI).

---

## 1. Perbandingan Singkat SQL vs VartaQL

| Fitur | SQL (`QueryLanguage::Sql`) | VartaQL (`QueryLanguage::VartaQl`, v0.4) |
| :--- | :--- | :--- |
| **Gaya Sintaks** | Deklaratif standar (`SELECT ... FROM ... WHERE ...`) | Pipeline fluent berbasis dot (`coll.where(...).select(...)`) |
| **Identitas Record** | Kolom `_id` (string/UUID) | Field `_id` (string/UUID) |
| **Identifier Escaping** | Double quote `"nama kolom"` | Backtick `` `nama.field` `` |
| **Parameter** | Posisional `$1`, `$2` atau `$nama` | Named parameter `$nama` |
| **Mutasi Tanpa Filter** | Ditolak (`UPDATE`/`DELETE` wajib `WHERE`) | Ditolak (`update`/`delete` wajib `.where(...)`) |
| **Execution Engine** | Dikompilasi ke `varta-ir` yang sama | Dikompilasi ke `varta-ir` yang sama |

---

## 2. DDL — Koleksi, Tabel, Index, Branch & VartaRules

### 2.1 Membuat Koleksi / Tabel
- **VartaQL:**
  ```vql
  create collection users
  ```
- **SQL:**
  ```sql
  CREATE TABLE users (
    _id TEXT PRIMARY KEY,
    email TEXT UNIQUE NOT NULL,
    age INT CHECK (age >= 0),
    balance DECIMAL(18, 2),
    dept_id TEXT REFERENCES depts(_id),
    PRIMARY KEY (_id),
    FOREIGN KEY (dept_id) REFERENCES depts(_id)
  );
  ```
  - Tipe kolom SQL yang didukung: `TEXT`/`VARCHAR`/`STRING`, `INT`/`INTEGER`/`BIGINT`, `FLOAT`/`DOUBLE`, `BOOL`/`BOOLEAN`, `DECIMAL(p, s)` / `NUMERIC(p, s)`, `DATE`, `TIMESTAMP`, `BYTES`/`BLOB`.
  - Constraint yang didukung: `PRIMARY KEY`, `NOT NULL`, `NULL`, `UNIQUE`, `REFERENCES`, `FOREIGN KEY (...) REFERENCES ...`, `CHECK (...)`.
- **Hasil:** `Mutated { affected: 0 }` (CLI: `OK (0 rows affected)`).

### 2.2 Menghapus Koleksi / Tabel
- **VartaQL:**
  ```vql
  users.drop()
  users.drop(if_exists: true)
  ```
- **SQL:**
  ```sql
  DROP TABLE users;
  DROP TABLE IF EXISTS users;
  ```
- **Hasil:** `Mutated { affected: 0 }` (ditolak dengan `Conflict` jika masih direferensikan oleh `FOREIGN KEY` atau `VartaRule` aktif).

### 2.3 Membuat Index
- **VartaQL:**
  ```vql
  create index idx_users_age on users(age)
  ```
- **SQL:**
  ```sql
  CREATE INDEX idx_users_age ON users (age);
  CREATE UNIQUE INDEX idx_users_email ON users (email);
  ```
- **Hasil:** `Mutated { affected: 0 }`.

### 2.4 Copy-on-Write Branches (`M14`)
- **SQL:**
  ```sql
  CREATE BRANCH dev;
  CREATE BRANCH dev_child FROM dev;
  SHOW BRANCHES;
  DROP BRANCH dev_child;
  ```
- **Hasil:**
  - `CREATE BRANCH` / `DROP BRANCH`: `Mutated { affected: 0 }` (mengembalikan `Conflict` jika branch punya child atau transaksi aktif).
  - `SHOW BRANCHES`: `Rows` dengan kolom `name`, `parent`, `base_seq`, `created_at_ns`, `delta_bytes`:
    ```text
    +-----------+--------+----------+---------------------+-------------+
    | name      | parent | base_seq | created_at_ns       | delta_bytes |
    +-----------+--------+----------+---------------------+-------------+
    | main      | main   | 0        | 1797318000000000000 | 0           |
    | dev       | main   | 12       | 1797318100000000000 | 1024        |
    +-----------+--------+----------+---------------------+-------------+
    ```

### 2.5 VartaRules — Cross-Record Invariants (`TD02`)
- **SQL:**
  ```sql
  CREATE RULE non_negative_bal AS SELECT FALSE FROM accounts WHERE bal < 0;
  CREATE RULE min_total AS SELECT FALSE FROM accounts HAVING SUM(bal) < 1000;
  SHOW RULES;
  DROP RULE non_negative_bal;
  DROP RULE IF EXISTS non_negative_bal;
  ```
- **Catatan Kontrak `CREATE RULE`:**
  - Membutuhkan hak `Admin` (`*`).
  - Query assertion harus read-only `SELECT` berkolom tunggal boolean (`TRUE` = valid; `FALSE` / `NULL` = `ConstraintViolation`; 0 baris / `HAVING` kosong = valid).
  - Mutasi pada koleksi yang diatur rule otomatis berjalan di `IsolationLevel::Serializable`; transaksi eksplisit `SnapshotIsolation` akan ditolak (`InvalidQuery`).
- **Hasil:**
  - `CREATE RULE`: `Mutated { affected: 0 }` (gagal dengan `ConstraintViolation` jika data yang sudah ada melanggar rule).
  - `DROP RULE`: `Mutated { affected: 1 }` (atau `0` jika `IF EXISTS` dan rule tidak ada).
  - `SHOW RULES`: `Rows` dengan kolom `name`, `version`, `scope_collections`, `assertion_sql`, `enabled`.

---

## 3. DML — Insert, Get, Update, Delete

### 3.1 Insert
- **VartaQL:**
  ```vql
  users.insert({"_id": "u1", "name": "Ayu", "age": 28, "active": true})
  ```
- **SQL:**
  ```sql
  INSERT INTO users (_id, name, age, active) VALUES ('u1', 'Ayu', 28, TRUE);
  ```
- **Hasil:** `Mutated { affected: 1 }`.

### 3.2 Get by Primary Key (`VartaQL`)
- **VartaQL:**
  ```vql
  users.get("u1")
  ```
- **SQL ekuivalen:**
  ```sql
  SELECT * FROM users WHERE _id = 'u1';
  ```
- **Hasil:**
  - VartaQL `.get(...)`: `Document(Some({ "_id": "u1", "name": "Ayu", "age": 28, "active": true }))` atau `Document(None)` jika tidak ditemukan.
  - SQL `SELECT`: `Rows` (1 baris atau 0 baris).

### 3.3 Update (Wajib Filter)
- **VartaQL:**
  ```vql
  users.where(_id == "u1").update({"age": 29})
  users.where(active == false).update({"tier": "archived"}).take(100)
  ```
- **SQL:**
  ```sql
  UPDATE users SET age = 29 WHERE _id = 'u1';
  ```
- **Hasil:** `Mutated { affected: 1 }` (tanpa `.where(...)` / `WHERE` akan ditolak dengan `InvalidQuery`).

### 3.4 Delete (Wajib Filter)
- **VartaQL:**
  ```vql
  users.where(_id == "u1").delete()
  users.where(age < 18).delete().take(50)
  ```
- **SQL:**
  ```sql
  DELETE FROM users WHERE _id = 'u1';
  ```
- **Hasil:** `Mutated { affected: 1 }`.

---

## 4. Query, Filter, Join, Agregasi, CTE & Temporal

### 4.1 Filter, Proyeksi, Alias, Sort, Limit & Offset
- **VartaQL:**
  ```vql
  users
    .where(age >= 20 and active == true)
    .select(_id, user_name = name, age)
    .sort(age desc, name asc)
    .take(10)
  ```
- **SQL:**
  ```sql
  SELECT DISTINCT _id, name AS user_name, age
  FROM users
  WHERE age >= 20 AND active = TRUE
  ORDER BY age DESC, name ASC
  LIMIT 10 OFFSET 0;
  ```
- **Hasil:** `Rows { chunks: [[...]], total_rows: N }`:
  ```text
  +-----+-----------+-----+
  | _id | user_name | age |
  +-----+-----------+-----+
  | u2  | Budi      | 35  |
  | u1  | Ayu       | 29  |
  +-----+-----------+-----+
  ```

### 4.2 Grouping & Agregasi
Fungsi agregat yang didukung di SQL dan VartaQL: `COUNT(*)` / `count()`, `SUM(col)` / `sum(col)`, `MIN(col)` / `min(col)`, `MAX(col)` / `max(col)`, `AVG(col)` / `avg(col)`.

- **VartaQL:**
  ```vql
  orders
    .where(status == "paid")
    .group(customer_id)
    .aggregate(order_count = count(), total_spent = sum(amount))
    .sort(total_spent desc)
    .take(5)
  ```
  *(Catatan VartaQL v0.4: gunakan `.group(...)`, `.aggregate(...)`, dan `.take(...)`; nama lama `.group_by()`, `.agg()`, dan `.limit()` hanya tersedia jika mode dialek `0.2-legacy` diaktifkan.)*
- **SQL:**
  ```sql
  SELECT customer_id, COUNT(*) AS order_count, SUM(amount) AS total_spent
  FROM orders
  WHERE status = 'paid'
  GROUP BY customer_id
  HAVING SUM(amount) > 100
  ORDER BY total_spent DESC
  LIMIT 5;
  ```
- **Hasil:** `Rows` dengan kolom `customer_id`, `order_count`, `total_spent`.

### 4.3 Join
- **VartaQL:** (`inner` default atau `"left"` eksplisit)
  ```vql
  orders.join(users, customer_id == _id).select(_id, name, amount)
  orders.join(users, customer_id == _id, "left").select(_id, name)
  ```
- **SQL:** (`INNER JOIN` / `JOIN`, `LEFT [OUTER] JOIN`)
  ```sql
  SELECT o._id, u.name, o.amount
  FROM orders o
  INNER JOIN users u ON o.customer_id = u._id
  WHERE o.amount >= 50;
  ```
- **Hasil:** `Rows` hasil penggabungan record.

### 4.4 Set Operations (`UNION`, `INTERSECT`, `EXCEPT`) & CTE (`WITH`)
- **VartaQL:**
  ```vql
  orders_eu.where(total > 10).union(orders_us.where(total > 10))
  ```
- **SQL:**
  ```sql
  WITH paid AS (
    SELECT customer_id, SUM(amount) AS total
    FROM orders
    WHERE status = 'paid'
    GROUP BY customer_id
  )
  SELECT customer_id, total FROM paid
  UNION ALL
  SELECT customer_id, total FROM archived_paid;
  ```
  *(SQL juga mendukung `UNION [DISTINCT|ALL]`, `INTERSECT [DISTINCT|ALL]`, `EXCEPT [DISTINCT|ALL]`, serta `FROM (SELECT ...) sub`.)*
- **Hasil:** `Rows` gabungan hasil query.

### 4.5 Time-Travel / Historical Reads (`AS OF`)
- **VartaQL:**
  ```vql
  accounts.as_of(42).where(_id == "a1").select(_id, bal)
  ```
- **SQL:**
  ```sql
  SELECT _id, bal FROM accounts AS OF SYSTEM TIME 42 WHERE _id = 'a1';
  ```
  *(Parameter angka adalah `CommitSeq` atau timestamp nanodetik sesuai batas retensi MVCC `M14`; jika sudah ter-GC mengembalikan error `SnapshotExpired` / `InvalidQuery`.)*
- **Hasil:** `Rows` sesuai snapshot historis pada titik waktu tersebut.

---

## 5. Transaksi, `EXPLAIN`, dan Assertion (`ensure`)

- **Kontrol Transaksi (SQL & VartaQL):**
  ```sql
  BEGIN;
  UPDATE accounts SET bal = 900 WHERE _id = 'a1';
  UPDATE accounts SET bal = 1100 WHERE _id = 'a2';
  COMMIT;
  -- atau ROLLBACK;
  ```
  - **Hasil:** `Mutated { affected: 0 }` untuk `BEGIN`/`COMMIT`/`ROLLBACK` (dalam mode REPL/script).
- **`EXPLAIN` (SQL & VartaQL):**
  ```sql
  EXPLAIN SELECT * FROM users WHERE _id = 'u1';
  ```
  ```vql
  explain users.where(_id == "u1").select(_id, name)
  ```
  - **Hasil:** `Rows` berisi rencana eksekusi fisik (mis. `PrimaryKeyLookup`, `IndexScan`, `CollectionScan`, `SsiTracked`).
- **Pre-condition `ensure` (VartaQL):**
  ```vql
  ensure accounts.get("a1").bal >= 100
  ```
  - **Hasil:** Melanjutkan eksekusi jika terpenuhi; gagal dengan `AssertionFailed` jika kondisi salah.

---

## 6. Operator, Tipe, Fungsi Skalar & Cast

| Kategori | SQL | VartaQL |
| :--- | :--- | :--- |
| **Perbandingan** | `=`, `<>` / `!=`, `<`, `<=`, `>`, `>=`, `BETWEEN`, `IN (...)`, `LIKE` | `==`, `!=`, `<`, `<=`, `>`, `>=` |
| **Logika (3-Valued)** | `AND`, `OR`, `NOT` | `and`, `or`, `not` |
| **Null & Missing** | `IS NULL`, `IS NOT NULL`, `IS MISSING`, `IS NOT MISSING` | `== null`, `!= null` |
| **Kondisional** | `CASE WHEN ... THEN ... ELSE ... END`, `COALESCE(a, b)`, `NULLIF(a, b)` | `if(cond, a, b)` |
| **String** | `LOWER(s)`, `UPPER(s)`, `LENGTH(s)` / `CHAR_LENGTH(s)` / `LEN(s)` | `lower(s)`, `upper(s)`, `len(s)` |
| **Numerik & Temporal** | `ABS(x)`, `ROUND(x, n)`, `DECIMAL(s)`, `DATE(s)`, `TIMESTAMP(s)` | `abs(x)`, `round(x, mode, n)`, `decimal(s)` |
| **Cast** | `CAST(x AS INT|FLOAT|BOOL|TEXT|DECIMAL)` | `cast(x, int|float|bool|string|decimal)` |

---

## 7. Referensi Singkat CLI (`vartadb`)

- Menjalankan query non-interaktif:
  ```sh
  vartadb query --language sql --format table "SELECT _id, name FROM users;"
  vartadb query --language vartaql --format json 'users.where(age >= 20).select(_id, name)'
  ```
- Meta-command di mode interaktif (`vartadb shell`):
  - `\language sql` / `\language vartaql` — ganti bahasa aktif.
  - `\dt` — tampilkan daftar tabel/koleksi.
  - `\d <tabel>` — tampilkan skema & index tabel.
  - `\format table|json|csv` — ganti format output.
  - `\timing on|off` — tampilkan durasi eksekusi query.
  - `\q` — keluar dari shell.
