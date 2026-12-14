# VartaQL Spec v0.3: Usulan Redline

Hasil review 10 Des 2026. Teks usulan ditulis dalam bahasa Inggris agar bisa langsung ditempel ke spec. Item bertanda **[Keputusan]** butuh pilihan desain dari Anda.

## A. Perbaikan kontradiksi

### A1. Literal boolean dan cap mutasi (§2, §3, L23)

**Masalah:** `where(true)` tidak bisa diturunkan dari grammar, jadi L23 menghasilkan parse error, bukan `RESOURCE_LIMIT`.

**§3, ganti rule `predicate`:**

```ebnf
predicate = "(" expr ")"
          | path cmp value
          | "true" | "false"
          | "is_null" "(" path ")"
          | "is_missing" "(" path ")" ;
```

**§2, ganti kalimat tentang tautologi:**

> The affected-row cap applies to every mutation regardless of its filter. The server performs no tautology detection; `where(true)` and `where(1 == 1)` are subject to the same cap as any other filter.

### A2. Tie-break sort (§4, Sorting)

**Masalah:** "internal record ID" tidak terlihat user, sehingga L01 ambigu (u1 dan u5 sama-sama `age: 28`).

> Equal keys break ties by ascending `_id`. `_id` is a string of at most 512 bytes, unique per collection, compared by UTF-8 byte order (P1).

Expected L01 tetap `u4`, `u1`.

### A3. Batas request (§2)

**Ganti** "Each line is a separate request; multiline whitespace within one query is allowed." **dengan:**

> A request is exactly one complete statement, delimited by the transport: one protocol message, or in `.vql` files and the REPL, a statement ended by a blank line. Line breaks inside a statement are insignificant whitespace.

### A4. Alias legacy (§0 dan §3)

> The canonical grammar contains only `take`, `group`, and `aggregate`. The legacy spellings `limit`, `group_by`, and `agg` are accepted only under the negotiated dialect `vql-legacy`, are lowered to the canonical IR, and are rewritten by the formatter. They never appear in the `vartaql` dialect.

### A5. Urutan implementasi dan fase fixture (§7, §8)

- M4a: lulus L01–L13, L15–L17, L22–L24.
- M4b: lulus L14, karena butuh SQL frontend.
- L21 (error stream di tengah transfer) pindah ke fase **P1**, karena invariannya ada di §5.

### A6. Kode error kanonis (§5)

Tambahkan ke daftar: `UNKNOWN_COMMIT`, `ALREADY_EXISTS` (duplicate `_id`, collection, index), `NOT_FOUND`, `DEADLINE_EXCEEDED`, `CANCELLED`, `UNAUTHENTICATED`.

### A7. L20 harus punya hasil tunggal

Pecah menjadi empat fixture:

| ID | Skenario | Expected |
|---|---|---|
| L20a | Approval replay | `CONFLICT` |
| L20b | Approval expired | `CONFLICT` |
| L20c | Cross-tenant use | `FORBIDDEN` |
| L20d | SQL bypass of required preview | `FORBIDDEN` |

## B. Celah semantik dan keamanan

### B1. Hilangkan oracle enumerasi field (§4, L05, L11)

**Masalah:** `UNKNOWN_FIELD` untuk field yang tidak ada dan `FORBIDDEN` untuk field tanpa izin membuat penyerang bisa menebak skema.

> Fields the principal may not read are treated as nonexistent for binding: `UNKNOWN_FIELD` on strict schemas, `missing` on flexible collections. `FORBIDDEN` is reserved for operation-level denials (collection or effect). Error suggestions never include names the principal cannot read. The audit log records the true reason.

Ubah L11 menjadi: field tanpa izin berperilaku identik dengan field yang tidak ada. Trade-off: debugging lebih sulit, jadi sediakan detail hanya lewat audit log.

### B2. Determinisme error tipe (§4)

**Masalah:** `TYPE_ERROR` bergantung data dan urutan scan; index scan bisa melewati baris yang membuat collection scan gagal (melanggar L15).

> Operand checks run in this order: (1) if either operand is `null` or `missing`, the result is `U`; (2) otherwise, a type-family mismatch raises `TYPE_ERROR`. An indexed field enforces a single type family at write time; a write of another family is rejected with `TYPE_ERROR`. The planner may use an index only if it contains an entry for every row, including `null` and `missing` entries, so index and collection scans yield identical results or identical errors.

**[Keputusan]** Perbandingan `i64` dan `f64`. Opsi 1: izinkan perbandingan eksak secara matematis (disarankan, karena satu dokumen `price: 99.5` tidak lagi menggagalkan `price > 100` untuk seluruh collection). Opsi 2: tetap ketat, lalu dokumentasikan bahwa data bertipe campuran membuat query gagal.

### B3. Aturan mutasi P1 (§2, §5)

- **Isolasi:**

  > Each mutation executes atomically against a single snapshot. At commit, write-write conflicts on any touched row return `CONFLICT`, and the filter is revalidated against committed state. P1 minimum isolation is snapshot isolation.

- **Semantik patch:**

  > `update` replaces each named top-level field entirely (no deep merge); `null` stores `null`. To remove a field, use the terminal stage `.unset(name {, name})` (provisional syntax).

- **Batch di bawah cap:**

  > A mutation may follow `.sort(keys).take(n)` only if `n` does not exceed the affected-row cap. Ties are resolved by `_id`, so the target set is deterministic.

  Tambahkan fixture **L25**: `users.where(age > 20).sort(_id).take(100).delete()` menghapus tepat 100 baris pertama berdasarkan `_id`.

- **Mutasi lewat `get`:**

  > A mutation addressed through `get` requires exactly one matching record. Zero records returns `NOT_FOUND` with no effect on any record.

  Ini menutup lubang pada contoh transfer di §6: tanpa aturan ini, receiver yang tidak ada membuat sender di-debit dan uang hilang. Tambahkan juga `ensure` bahwa kedua akun ada.

### B4. Guarded mutation tidak boleh dilewati (§6)

> A collection policy flag `protected` (owned by server or tenant, never by a query definer) forces every write to that collection through change, preview, and approval, including plain `update`/`delete` and all SQL writes. Guard values supplied by a definer may only tighten policy: `max_affected` must not exceed the server cap, and `require_preview` / `require_approval` cannot be set below policy.

### B5. Parameter di `take` (§3)

```ebnf
read_stage = ... | "." "take" "(" ( uint | parameter ) ")" ;
```

> A `take` parameter must bind to an `i64` with `0 <= n <= server limit`.

Tujuannya mencegah client menyusun query dengan string-concat dan mencegah plan cache terpecah per nilai.

### B6. Urutan evaluasi di shared IR (§5)

> Each boolean node in the IR carries `eval_order: ordered | unordered`. VartaQL lowers `and`/`or` as `ordered` (left-to-right with short-circuit); SQL S1 lowers them as `unordered`. The optimizer may reorder only `unordered` nodes, or `ordered` nodes proven equivalent including errors.

## C. Hal yang belum didefinisikan

### C1. Skema dan tipe

- **Strict schema (provisional):** `create collection users strict { name: string, age: i64? }`. Tanpa `strict`, collection bersifat flexible.
- **Tipe:** tambahkan `timestamp` (UTC, mikrodetik, literal `timestamp("...")`). **[Keputusan]** Definisikan `decimal(p, s)` sebelum contoh transfer P2 dirilis; uang tidak boleh memakai `f64`.
- **Nama tipe kontrak:** `int` = `i64`, `float` = `f64`; samakan penulisan di seluruh spec.
- **Lexer:** literal durasi (`500ms`, `2s`) dan ukuran (`64MiB`) hanya valid pada posisi `contract` dan `context`.

### C2. Komposisi stage (P2)

| Setelah stage | Stage berikut yang diizinkan |
|---|---|
| `where` | semua |
| `select` | `where`, `sort`, `take` |
| `sort` | `select`, `take`, `where` |
| `take` | `select`, `sort`, `take` |
| `group` | hanya `aggregate` |
| `aggregate` | `where`, `sort`, `take`, `select` |
| `join` | `where`, `select`, `sort`, `take`, `group` |

Komposisi lain ditolak dengan `INVALID_QUERY` dan pesan migrasi yang jelas.

### C3. Join dan agregasi

> In stages after `join`, a leading segment equal to a join alias resolves to that alias. If it also names a field of the input shape, the query is rejected as ambiguous (`INVALID_QUERY`); the caller must alias or backtick-quote it.

- Field sisi kanan pada left join yang tidak cocok bernilai `missing`.
- Kunci join `null` atau `missing` tidak pernah cocok.
- `null` dan `missing` pada kunci `group` membentuk grup terpisah.
- `count()` menghitung semua baris; `count(path)` hanya menghitung baris dengan `path` bukan `null` dan bukan `missing`.
- `sum` mengembalikan `null` jika tidak ada nilai non-null (bukan hanya "grup kosong", karena grup tidak pernah kosong).

### C4. Reserved word

Daftar eksplisit untuk P1: `create collection index begin commit rollback where select sort take get insert update delete asc desc and or not true false null is_null is_missing bytes date`.

Kata untuk P2 ke atas (`change preview query transaction ensure context watch as_of traverse nearest target action guard contract group aggregate join on type count sum min max avg`) dijadikan **contextual keyword**: hanya dikenali pada posisi klausa atau awal statement, sehingga field umum seperti `type`, `action`, `target` tetap bisa dipakai tanpa backtick. Keyword baru hanya boleh masuk lewat kenaikan versi dan version negotiation; formatter meng-escape otomatis dengan backtick.

### C5. Lain-lain

- `select` tidak pernah menambah field secara implisit; `_id` hanya ikut jika disebut.
- `order` tanpa arah berarti `asc` (tulis eksplisit di spec).
- Matriks fixture: tambahkan kolom expected terpisah untuk strict dan flexible pada setiap ID (misalnya `is_missing` selalu `F` pada field non-opsional di strict schema).
- L15: gunakan query dengan `sort`, karena query tanpa sort memang berurutan tidak terdefinisi.
