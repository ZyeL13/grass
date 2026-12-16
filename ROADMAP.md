# Grass Roadmap — Arsitektur Pipeline Compiler (grassc)

Dokumen ini adalah peta jalan, bukan spek statis. Setiap tahap dicatat
dengan status jujur per versi terakhir (v1.0.6), supaya jelas mana yang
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
- **Identitas Grass** (ditegaskan zyel 13 Des 2026): kesederhanaan
  sintaks Python, explicitness dan predictability ala Go, safety
  guarantees yang diinspirasi Rust, native execution yang ringan.
  Posisi: bahasa scripting terkompilasi untuk automation dan
  agentic workflow di perangkat Android.
- **Compiler dipercaya dulu, baru agent diberi kunci.** Fondasi
  dibuktikan lewat test, audit, dan perilaku compiler yang
  konsisten — bukan lewat ambisi fitur yang belum perlu. Fitur
  baru tidak boleh merusak identitas yang sudah terbentuk.

Status per 16 Des 2026: v1.0.6 (audit round 10 fix). Jalur
v0.8 → v1.0.0 selesai 13 Des; v1.0.1–v1.0.6 adalah fix audit
round 5–10 (ownership provenance/join/temp/boundary discipline),
test-first, tanpa fitur baru — fondasi dibuktikan dulu, fitur
1.x parkir.

| # | Tahap | Status |
|---|-------|--------|
| 1 | Frontend CLI & Build Orchestrator | ✅ Ada |
| 2 | Lexer & Tokenizer | ⚠️ Separuh (tanpa INDENT/DEDENT — sengaja) |
| 3 | Parser & Untyped AST | ⚠️ Separuh (let/mut ✅ sejak v0.4, tanpa error recovery) |
| 4 | Name Resolution & Type Inference (types.rs) | ✅ Ada sejak v0.4 (HIR) |
| 5 | Ownership, Borrowing & Memory Strategy (borrow.rs) | ✅ borrow.rs v1 sejak v0.6; dialog interaktif + policy ✅ sejak v0.7 (RC belum) |
| 6 | Grass IR & Lowering | ⚠️ Separuh (flat list, bukan CFG/SSA; drop insertion ✅ sejak v0.6) |
| 7 | Native Codegen & Diagnostic Engine | ⚠️ Separuh besar (codegen ✅, kolom error ✅ sejak v0.4, snippet+caret di CLI ✅ v0.10, tanpa kode error) |

---

## 1. Frontend CLI & Build Orchestrator (`cmd/grass`, Go) — ✅ Ada

- Menerima perintah `run`, `build`, `check`, `fmt`, `version` (plus flag `--interactive`/`--strict`), mencari lokasi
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

## 5. Ownership, Borrowing & Memory Strategy Analyzer (`compiler/src/borrow.rs`) — ✅ v1 sejak v0.6

**Heap/collections ✅ sejak v0.5 (13 Des 2026):** array literal
`[1, 2, 3]`, indexing `a[0]` (bounds-check runtime dengan pesan
error, bukan crash), builtin `len(a)`, index-assignment `a[0] = ...`
(hanya array mutable), print array. Array dialokasikan di heap via
`malloc` dengan layout `[length, elem0, ...]`.

**borrow.rs v1 ✅ sejak v0.6 (13 Des 2026):** setiap array punya
satu pemilik. `b := a` memindahkan kepemilikan (move); memakai `a`
setelahnya adalah compile error yang menyebut array-nya pindah ke
mana, di baris:kolom yang tepat. Melihat array (`len`, index,
`print`, argumen fungsi yang hanya melihat) adalah borrow dan tidak
mengambil apa-apa. Fungsi diringkas (summary per parameter:
borrow / consumed / may-return) supaya `c := id(b)` memindahkan `b`
tapi `print(id(b))` tidak, dan elemen (`row := m[0]`) adalah
pinjaman, bukan milik. Array milik di-free di akhir `main`, saat
reassignment, tiap iterasi loop untuk deklarasi di dalam loop, dan
di akhir statement untuk temporary (`print([1, 2])`). Move
men-null-kan slot sumber dan `free(NULL)` adalah no-op, jadi drop
aman di semua jalur kontrol. Batas jujur v1: elemen array bersarang
belum di-free (hanya blok luar), dan variabel yang memiliki di satu
branch tapi meminjam di branch lain tidak di-drop — kemungkinan
leak di kasus langka, tidak pernah double-free.

**Yang belum (versi berikutnya):**

- **Minta keputusan jika ada trade-off:** nilai yang dibagi ke banyak
  pemilik atau ukurannya dinamis di heap — compiler meminta
  developer memilih eksplisit (misal `clone()`, `ref`, atau smart
  pointer `rc`/`arc`). Ini nyambung ke identitas Interactive
  Compiler Grass ("asks before it assumes"). Dialog butuh strategi
  nyata untuk dipilih; v1 membangun fondasi ownership-nya dulu.

## 6. Grass IR & Lowering (`compiler/src/ir.rs`) — ⚠️ Separuh

**Yang ada:** menurunkan AST menjadi Grass IR (daftar instruksi flat
dengan stack slot per fungsi).

**Yang belum ada:**

- **CFG/SSA.** IR saat ini bukan Control Flow Graph / SSA form.
- **Penyisipan drop/dealokasi deterministik ✅ sejak v0.6:**
  `borrow.rs` menyisipkan drop/move eksplisit ke HIR, lowering
  mengubahnya jadi instruksi `Drop`/`MoveVar` di IR.

## 7. Native Codegen & Diagnostic Engine (`codegen.rs` & `diag.rs`) — ⚠️ Separuh besar

**Codegen — ✅ Ada.** Menerjemahkan Grass IR ke instruksi mesin native
lewat cranelift-codegen dengan `is_pic = true` (aman di Bionic/Termux),
lalu menautkannya lewat `cc` menjadi binary native tanpa garbage
collector.

**Diagnostics — ⚠️ Separuh.** Format JSON sudah ada
(`{"diagnostics":[{"file","line","column","severity","message"}]}`),
dan CLI menampilkan baris sumber + caret (v0.10), tapi **belum
ada** kode error dan saran perbaikan (actionable fix) terstruktur;
itu pekerjaan setelahnya.

---

## Rencana versi

- **v0.4 — Types.** ✅ SELESAI 10 Des 2026 (93 tes; phone jalan
  0.4.0 sejak 13 Des 2026). Fokus khusus: pisahkan `types.rs` (HIR +
  immutable-by-default `let`/`mut` + kolom error akurat).
  Diputuskan 10 Des 2026.
- **v0.5 — Collections.** ✅ SELESAI 13 Des 2026 (112 tes; phone
  jalan 0.5.0 sejak 13 Des 11:10 WIB). Array + index + `len` +
  index-assignment + print array, heap via `malloc`, bounds-check
  runtime. Scope dipecah oleh zyel 13 Des 2026: collections dulu,
  `borrow.rs` menyusul.
- **v0.6 — Ownership.** ✅ SELESAI 13 Des 2026 (125 tes). `borrow.rs`
  v1 (tahap 5) + penyisipan drop di IR (tahap 6): array berhenti
  bocor, use-after-move ditolak dengan pesan yang menyebut pemilik
  baru. Dipilih zyel 13 Des 2026 11:33 WIB; dialog interaktif
  menyusul setelah fondasi ownership berdiri.
- **v0.6.1 — Audit round-4 fix.** ✅ SELESAI 13 Des 2026 (134 tes,
  phone belum pull). Audit independen verdict REJECT: satu
  use-after-free (SEC-1), bypass perbandingan array/string lewat
  wrapper polimorfik (H1), dua false-move (M1/M2), satu leak
  rekursif (M3), plus low/info — semuanya diperbaiki atas pilihan
  zyel "fix semua". Detail: BUILD-REPORT §17.
- **v0.7 — Dialog interaktif + policy file.** ✅ SELESAI 13 Des 2026
  (139 tes, phone belum pull). Dipilih zyel 13 Des 17:33 WIB.
  Trade-off kepemilikan ambigu (`if` value owned di satu cabang,
  borrowed di cabang lain): auto memilih leak + melaporkan biaya,
  `--interactive` bertanya sekali (Flexible/Lightweight/Fast) dan
  mencatat jawaban ke `grass.policy`, `--strict` menolak tanpa
  policy. `grassc` tidak pernah prompt — keputusan dilaporkan
  sebagai JSON, Go CLI yang merender dialog. Strategi clone =
  salinan dangkal blok array (memcpy). Detail: BUILD-REPORT §18.
- **v0.8 — Collections QoL.** ✅ SELESAI 13 Des 2026 (144 tes).
  `push(a, v)` fungsional (salinan tumbuh, exact-size, O(n^2)
  dinyatakan), `for x in a`, `break`/`continue`, `&&`/`||`
  short-circuit. Detail: BUILD-REPORT §19.
- **v0.9 — Fungsi block-bodied + `return`.** ✅ SELESAI 13 Des 2026
  (148 tes). Setiap jalur wajib return (dicek), parameter mutable,
  local owned di-drop di return setelah nilai disimpan, provenance
  return gabung ke summary yang sama. Detail: BUILD-REPORT §20.
- **v0.10 — Diagnostik + formatter.** ✅ SELESAI 13 Des 2026
  (149 tes). Error menampilkan baris sumber + caret; `grass fmt`
  [--check] reindent per kedalaman kurung. Detail: BUILD-REPORT §21.
- **v1.0.0 — Stabilisasi.** ✅ SELESAI 13 Des 2026. Grammar
  dibekukan, contoh program utuh `examples/sieve.grass`, audit
  adversarial internal (for+push borrower, block-fn move) lolos.
  Detail: BUILD-REPORT §22. Berikutnya 1.x: RC, maps, package
  manager, LSP, LLVM, arc JSON/HTTP — semua menunggu keputusan zyel.
- **v1.0.1–v1.0.6 — Audit round 5–10 fix.** ✅ 13–16 Des 2026
  (201 tes di v1.0.6). Enam audit independen berturut-turut
  REJECT di ownership boundary; setiap fix test-first, prinsip
  umum: nilai yang menyeberangi boundary tanpa provenance
  owned-fresh terbukti di semua jalur — termasuk elemen
  borrowed yang terkandung di container/call/push — di-deep-clone
  (diumumkan) atau declared-leak yang benar-benar dihormati
  (free temp dicabut + drop lokal ditekan). Detail:
  BUILD-REPORT §23–§28.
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
