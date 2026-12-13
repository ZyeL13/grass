# Grass Roadmap — Arsitektur Pipeline Compiler (grassc)

Dokumen ini adalah peta jalan, bukan spek statis. Setiap tahap dicatat
dengan status jujur per versi terakhir (v0.5.0), supaya jelas mana yang
sudah ada, mana yang separuh, dan mana yang belum disentuh sama sekali.

Prinsip yang mengikat semua tahap:

- **Go itu shell, Rust itu otak.** Go (CLI) memanggil Rust (grassc)
  sebagai subprocess; tidak ada daemon, HTTP, atau gRPC di antaranya.
- **Kurung kurawal, bukan indentasi.** Grass memakai `{}`. Lexer TIDAK
  akan dibuat indentation-sensitive — keputusan eksplisit 10 Des 2026.
  "Python-like readability" diwujudkan lewat sintaks yang bersih tanpa
  titik koma wajib, bukan lewat indentasi. (Titik koma saat ini masih
  diterima sebagai opsional di akhir statement — lihat F4 di
  BUILD-REPORT — penghapusan total adalah keputusan terpisah.)
- **Termux first-class.** Semua tahap harus jalan di Android ARM64
  (Bionic libc), bukan cuma di VM.
- **Compiler boleh memutuskan, tidak boleh menyembunyikan biaya.**
  Kalau ada trade-off performa/memori, compiler harus bilang.

Status per 13 Des 2026 (v0.5.0 collections selesai di repo; phone
sudah jalan 0.4.0 sejak 13 Des 10:33 WIB, pull v0.5 menunggu zyel):

| # | Tahap | Status |
|---|-------|--------|
| 1 | Frontend CLI & Build Orchestrator | ✅ Ada |
| 2 | Lexer & Tokenizer | ⚠️ Separuh (tanpa INDENT/DEDENT — sengaja) |
| 3 | Parser & Untyped AST | ⚠️ Separuh (let/mut ✅ sejak v0.4, tanpa error recovery) |
| 4 | Name Resolution & Type Inference (types.rs) | ✅ Ada sejak v0.4 (HIR) |
| 5 | Ownership, Borrowing & Memory Strategy (borrow.rs) | ⚠️ Heap/collections ✅ sejak v0.5 (array); borrow.rs ❌ belum (berikutnya) |
| 6 | Grass IR & Lowering | ⚠️ Separuh (flat list, bukan CFG/SSA; tanpa drop insertion) |
| 7 | Native Codegen & Diagnostic Engine | ⚠️ Separuh besar (codegen ✅, kolom error ✅ sejak v0.4, diagnostik tanpa kode/snippet/saran) |

---

## 1. Frontend CLI & Build Orchestrator (`cmd/grass`, Go) — ✅ Ada

- Menerima perintah `run`, `build`, `check`, `version`, mencari lokasi
  binary `grassc`, lalu mengeksekusinya sebagai subprocess dengan
  output diagnostik berformat JSON.
- Wajib membersihkan temp directory di semua jalur keluar (termasuk
  saat compile error atau non-zero exit) tanpa mengandalkan defer yang
  terpotong `os.Exit` — fix F1 (v0.1.1): hanya `main()` yang memanggil
  `os.Exit`, semua command mengembalikan exit code.

## 2. Lexer & Tokenizer (`compiler/src/lexer.rs`) — ⚠️ Separuh

**Yang ada:** memecah source `.grass` menjadi stream token dengan
informasi `line` + `column` per token.

**Yang TIDAK ada — dan tidak akan ada:** token INDENT / DEDENT /
NEWLINE. Grass memakai `{}` kurung kurawal, bukan indentasi ala
Python. Mengubah lexer jadi indentation-sensitive akan merusak parser
eksisting tanpa memberi apa-apa yang belum dimiliki sintaks sekarang.

**Yang masih kurang:** token belum membawa `byte_offset` (baru `line`
dan `column`); lexer berhenti di error pertama (satu diagnostik per
compile, by design di v0).

## 3. Parser & Untyped AST (`compiler/src/ast.rs`) — ⚠️ Separuh

**Yang ada:** parser + AST untuk `fn` (termasuk `=>` expression body
sejak v0.3), `:=` / `=`, `if`/`else`/`else if`, `while`, `print`,
if-expression, call, dan rekursi.

**Yang belum ada:**

- **Error recovery.** Parser berhenti di error pertama (`Result<…,
  Diagnostic>`); satu compile hanya melaporkan satu kesalahan.
  Sinkronisasi di batas statement/blok adalah pekerjaan masa depan,
  bukan v0.4.

**Yang sudah ada sejak v0.4:** immutable by default — `let x = ...`
immutable, `let mut x = ...` dan `x := ...` mutable (opsi A).

## 4. Name Resolution & Type Inference (`compiler/src/types.rs`) — ✅ Ada sejak v0.4

**Selesai di v0.4 (10 Des 2026).** File `types.rs` sudah ada dan
menghasilkan HIR (Typed AST) — `HirExpr`, `HirStmt`, `HirBody`,
`HirFunction`, `HirModule` — di mana setiap ekspresi sudah punya
tipe statis yang pasti. Inferensi unifikasi pindah keluar dari
`ir.rs`: parameter/return mulai sebagai type variable, dibatasi oleh
body dan call site; parameter yang tidak dibatasi tetap fleksibel per
call site (jadi `id()` bekerja untuk number/string/bool dalam satu
program).

**Yang dikerjakan di v0.4:**

1. **Pisahkan `types.rs`** — symbol resolution (scoping variabel dan
   fungsi) dan type inference pindah keluar dari `ir.rs` ke modul
   sendiri, menghasilkan HIR. ✅
2. **Immutable by default (`let`/`mut`).** Variabel defaultnya `let`
   (immutable); mutasi harus eksplisit pakai `mut`. ✅
3. **Kolom error akurat.** Error tipe menunjuk kolom sebenarnya
   (node AST membawa `line` + `column` sejak v0.4). ✅

**Keputusan desain (diputuskan zyel 10 Des 2026 18:31 WIB, opsi A):**
`:=` tetap dipertahankan sebagai shorthand untuk `let mut`.
Ditolak: `:=` sebagai shorthand `let` immutable, dan `:=` diganti
emoticon `:)` / `:(` (diusulkan dan ditolak malam yang sama).

## 5. Ownership, Borrowing & Memory Strategy Analyzer (`compiler/src/borrow.rs`) — ❌ Belum

**Heap/collections ✅ sejak v0.5 (13 Des 2026):** array literal
`[1, 2, 3]`, indexing `a[0]` (bounds-check runtime dengan pesan
error, bukan crash), builtin `len(a)`, index-assignment `a[0] = ...`
(hanya array mutable), print array. Array dialokasikan di heap via
`malloc` dengan layout `[length, elem0, ...]` dan **belum di-free**
— biayanya dinyatakan terang-terangan, bukan disembunyikan.

**borrow.rs ❌ belum** — itu langkah berikutnya, sekarang setelah
heap-nya benar-benar ada untuk dianalisis. Belum ada file
`borrow.rs`, pelacakan lifetime/kepemilikan, drop otomatis, atau
penolakan dangling/mut-aliasing/use-after-move.

**Yang dikerjakan di borrow.rs (versi berikutnya):**

- **Otomatis jika aman:** variabel lokal yang tidak lolos keluar scope
  dialokasikan di stack atau di-drop otomatis di akhir blok.
- **Minta keputusan jika ada trade-off:** nilai yang dibagi ke banyak
  pemilik atau ukurannya dinamis di heap — compiler menolak kompilasi
  implisit dan meminta developer memilih eksplisit (misal `clone()`,
  `ref`, atau smart pointer `rc`/`arc`). Ini nyambung ke identitas
  Interactive Compiler Grass ("asks before it assumes").
- **Tolak jika tidak terbukti aman:** dangling reference, mutability
  aliasing (dua referensi mutable bersamaan), dan use-after-move
  ditolak sebelum masuk codegen.

## 6. Grass IR & Lowering (`compiler/src/ir.rs`) — ⚠️ Separuh

**Yang ada:** menurunkan AST menjadi Grass IR (daftar instruksi flat
dengan stack slot per fungsi).

**Yang belum ada:**

- **CFG/SSA.** IR saat ini bukan Control Flow Graph / SSA form.
- **Penyisipan drop/dealokasi deterministik.** Sejak v0.5 array
  hidup di heap dan belum di-free; penyisipan drop datang bersama
  `borrow.rs`, berdasarkan hasil analisis borrow.

## 7. Native Codegen & Diagnostic Engine (`codegen.rs` & `diag.rs`) — ⚠️ Separuh besar

**Codegen — ✅ Ada.** Menerjemahkan Grass IR ke instruksi mesin native
lewat cranelift-codegen dengan `is_pic = true` (aman di Bionic/Termux),
lalu menautkannya lewat `cc` menjadi binary native tanpa garbage
collector.

**Diagnostics — ⚠️ Separuh.** Format JSON sudah ada
(`{"diagnostics":[{"file","line","column","severity","message"}]}`),
tapi **belum ada** kode error, cuplikan kode yang salah, dan saran
perbaikan (actionable fix). Perbaikan kolom (v0.4) adalah langkah
pertama; kode error + snippet + saran adalah pekerjaan setelahnya.

---

## Rencana versi

- **v0.4 — Types.** ✅ SELESAI 10 Des 2026 (93 tes; phone jalan
  0.4.0 sejak 13 Des 2026). Fokus khusus: pisahkan `types.rs` (HIR +
  immutable-by-default `let`/`mut` + kolom error akurat).
  Diputuskan 10 Des 2026.
- **v0.5 — Collections.** ✅ SELESAI 13 Des 2026 (112 tes, phone
  belum pull). Array + index + `len` + index-assignment + print
  array, heap via `malloc`, bounds-check runtime. Scope dipecah oleh
  zyel 13 Des 2026: collections dulu, `borrow.rs` menyusul.
- **Berikutnya — Ownership.** `borrow.rs` (tahap 5) + penyisipan
  drop di IR (tahap 6): array berhenti bocor, compiler mulai
  menolak yang tidak terbukti aman dan bertanya saat ada trade-off.
- **Setelah v0.5 (diparkir, bukan janji):**
  - `|>` pipeline + lambda, lalu `?` error propagation + `match`
    dengan `Ok`/`Err` (dari proposal Native Expression v0).
  - Built-in JSON/HTTP fetch, lalu contract/tx verifier — supaya Grass
    bisa dipakai menulis autonomous agent script langsung di Termux.
    Urutan dependensinya: collections → HTTP client + TLS di Android
    → JSON parse → verifier (eth_call + decode ABI). Garis keamanan:
    verifier itu read-only; apa pun yang sign/kirim tx tetap di balik
    preview + yes eksplisit pemilik, sama seperti aturan baw.
  - Package manager, formatter, testing command, LSP, LLVM sebagai
    backend opt-in (`--backend=llvm`).

## Yang sengaja TIDAK ada di roadmap ini

- **INDENT/DEDENT di lexer.** Ditolak eksplisit (lihat tahap 2).
- **Dua bahasa sebelum Hello World jalan.** Peringatan scope yang
  berlaku sejak awal: jangan membangun tooling tambahan sebelum satu
  program Grass benar-benar jalan — v0.3 sudah lewat titik itu, tapi
  prinsipnya tetap: satu versi, satu fokus.
