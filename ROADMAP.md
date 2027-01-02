# Grass Roadmap — Arsitektur Pipeline Compiler (grassc)

Dokumen ini adalah peta jalan, bukan spek statis. Setiap tahap dicatat
dengan status jujur per versi terakhir (v1.4.0; garis rilis publik
restart dari v3.29.5 development, §105), supaya jelas mana yang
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

Status per 18 Des 2026: v2.1.0 (maps). Jalur v0.8 → v1.0.0
selesai 13 Des; v1.0.1–v1.0.6 adalah fix audit round 5–10;
round 11 REJECT lagi, lalu audit fondasi
(`OWNERSHIP-FOUNDATION.md`) menyimpulkan model provenance tidak
bisa dipertahankan — v2.0.0 mengganti ownership jadi reference
counting, grammar tidak berubah, dialog pensiun (flag inert).
v2.1.0 menambah maps (perubahan grammar pertama sejak freeze,
minor bump) atas pilihan zyel: maps dibangun dulu, audit
independen atas fondasi RC + maps menyusul sebagai langkah
berikutnya. JSON/HTTP tetap parkir di belakang audit itu.

| # | Tahap | Status |
|---|-------|--------|
| 1 | Frontend CLI & Build Orchestrator | ✅ Ada |
| 2 | Lexer & Tokenizer | ⚠️ Separuh (tanpa INDENT/DEDENT — sengaja) |
| 3 | Parser & Untyped AST | ⚠️ Separuh (let/mut ✅ sejak v0.4, map literal + has/del ✅ sejak v2.1.0, tanpa error recovery) |
| 4 | Name Resolution & Type Inference (types.rs) | ✅ Ada sejak v0.4 (HIR; tipe map homogen ✅ sejak v2.1.0) |
| 5 | Ownership & Memory Strategy (rc.rs) | ✅ reference counting sejak v2.0.0, maps ✅ sejak v2.1.0 (borrow.rs + dialog v0.6–v1.0.6 pensiun) |
| 6 | Grass IR & Lowering | ⚠️ Separuh (flat list, bukan CFG/SSA; retain/release insertion ✅ sejak v2.0.0) |
| 7 | Native Codegen & Diagnostic Engine | ⚠️ Separuh besar (codegen ✅, kolom error ✅ sejak v0.4, snippet+caret di CLI ✅ v0.10, tanpa kode error) |

---

## 1. Frontend CLI & Build Orchestrator (`cmd/grass`, Go) — ✅ Ada

- Menerima perintah `run`, `build`, `check`, `fmt`, `version` (plus flag `--interactive`/`--strict`, inert sejak v2.0.0), mencari lokasi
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

## 5. Ownership & Memory Strategy (`compiler/src/rc.rs`) — ✅ RC sejak v2.0.0

**Heap/collections ✅ sejak v0.5 (13 Des 2026):** array literal
`[1, 2, 3]`, indexing `a[0]` (bounds-check runtime dengan pesan
error, bukan crash), builtin `len(a)`, index-assignment `a[0] = ...`
(hanya array mutable), print array.

**Sejarah:** v0.6–v1.0.6 memakai analisis provenance (`borrow.rs`:
move/borrow, summary fungsi, boundary deep-clone, declared-leak)
plus dialog interaktif v0.7. Tujuh audit independen berturut-turut
(round 4–11) REJECT: setiap fix menutup bentuk headline-nya, HIGH
berikutnya muncul satu boundary lebih dalam, biasanya di mekanisme
yang diperkenalkan fix sebelumnya. Audit fondasi
(`OWNERSHIP-FOUNDATION.md`, 16 Des 2026) menyimpulkan invariannya —
"tepat satu pemilik, di-free tepat sekali" — tidak bisa dijaga lewat
anotasi lokal atas ruang keadaan Pos × Prov × VarState × Summary ×
boundary × type-provenness; informasi hilang di summary, containment
laundering, dan join.

**v2.0.0 — reference counting:** blok array
`[refcount][length][depth][elem...]`; retain/release disisipkan di
situs sintaktis (satu aturan store untuk decl/assign/elemen/push/
index-assign/argumen/return: owned transfer, borrowed retain,
skalar diam). Nilai yang tipenya tidak terbukti (polimorfik) membawa
**depth tag** runtime di samping word-nya (-1 skalar/string, ≥0
array sedalam itu), jadi counting-nya eksak juga — tidak ada sudut
declared-leak, dan monomorfisasi tidak dibutuhkan untuk eksak.
Invarian: refcount = jumlah referensi hidup (slot + elemen +
temporary + argumen/return in-flight), free tepat di nol, rekursif
untuk array bersarang. Siklus referensi mustahil (occurs check
menolak tipe tak hingga), jadi tidak perlu cycle collector.
Semantik: sharing di mana-mana, write-through, error use-after-move
hilang, dialog/policy inert. Grammar tidak berubah; major bump
karena semantik berubah. Bukti: proof harness (`harness/`) —
oracle independen + enumerasi exhaustive-to-bound 272 program +
korpus trigger round 4–11 (44) + 18 bentuk leak flat di bawah cap
memori = 334/334, setelah harness yang sama menangkap kegagalan
v1.0.6 (272/334, semua HIGH round 11). Itu bukti sebatas bound-nya,
bukan bukti formal. Detail: BUILD-REPORT §29.

**v2.1.0 — maps:** kunci string, satu tipe nilai homogen per map
(inferensi seperti array; nilai heterogen ala JSON adalah keputusan
nanti, belum ada tipe `Value` dinamis). Literal `{"a": 1}`, map
kosong `{}` bertipe dari konteks, `m["a"]` (kunci hilang = pesan
runtime + exit 1), `m["a"] = v` insert/update, `len(m)`,
`for k in m` urutan insertion, builtin `has(m, "a")` / `del(m, "a")`
(`in` sudah berarti iterasi; grammar tumbuh minimal, keduanya jadi
keyword). Blok header `[refcount][length][shape][capacity]
[entries]` + buffer entries terpisah (insert boleh realloc tanpa
memindah header yang ditunjuk alias — write-through aman); kunci
disalin ke storage milik map, kunci hasil iterasi di-intern supaya
boleh escape; lookup/insert/delete linear scan O(n) dinyatakan
apa adanya. Word `depth` v2.0.0 digeneralisasi jadi **shape**
(kind bit array/map + child tag), jadi satu helper release
menelusuri nesting array/map urutan apa pun; siklus tetap mustahil
(occurs check menolak `T = Map<T>`). Bukti: harness diperluas
dengan bentuk map (producer × placement, return escape dari map
temporer, alias/update/delete/iterate, korpus map, leak map) =
500/500, leak-allowed 0. Detail: BUILD-REPORT §32,
OWNERSHIP-FOUNDATION §7.

**v2.1.2 — fix audit v2.1:** audit independen pertama atas RC +
maps REJECT (F1 HIGH kind proof name-global meracuni deklarasi
setelah `for`, RC-1 HIGH compiler abort di nesting dalam/chain
panjang, F2 MEDIUM shape word overflow ~62 level, RC-3 MEDIUM
harness). Fix: proof per-binding, shape bounded dua bit (0..=3,
eksak di kedalaman berapa pun), limit nesting/chain 256 dengan
diagnostik bersih + compile di thread stack besar, harness 529
dengan count assertion/stderr/negatif. Detail: BUILD-REPORT §34.
Re-audit: PASS WITH WARNINGS.

**v2.1.3 — fix warnings re-audit v2.1.2:** compile-time
polynomial via statement-chained type depth (fix algoritmik:
tipe berbagi `Rc`, unify by-reference, tipe HIR per node dicap
3 level — 800-chain 18 dtk → ~0,26 dtk), rekursi tanpa guard
(main di thread stack 64 MiB + budget 56 MiB, error bersih
exit 1; `f(500000)` jalan, `f(1000000)` berhenti bersih),
harness gate load-flaky (deep-70 iterasi dipotong, timeout leak
60 dtk, jobs 4 → 2), pointer bukti docs D1 (snapshot-push
GitHub title-only; bukti di BUILD-REPORT + commit lokal).
Detail: BUILD-REPORT §35, OWNERSHIP-FOUNDATION §9.

**v2.1.4 — phone test hang fix:** run test.sh pertama v2.1.3
di HP diam 23+ menit tanpa output (suite debug, 8 test thread,
dua run bersamaan, quiet capture menyembunyikan progres;
`run_binary` tanpa timeout). Fix: test Rust `--release`
(cache deps build-termux), test-threads 2, heartbeat 30 dtk +
stage timeout 1200 dtk dengan partial dump, lock anti
double-run, timeout 120 dtk per program hasil compile di
suite, alignment slot pthread. Detail: BUILD-REPORT §36.

**v2.1.5 — RSS pipe deadlock fix:** run HP v2.1.4 timeout
1200 dtk di 174/204 tes, `audit212_f1_for_name_reuse`
terpinpoint. Mekanisme: `run_rss_capped` pipe stdout dibaca
setelah exit; program print 200k baris > pipe buffer → child
block di write, parent polling selamanya. VM mode VA
menyembunyikannya; reproduksi x86 pakai
`GRASS_LEAK_CAP_MODE=rss`. Fix: capture ke file + deadline
120 dtk di semua subprocess wait (suite RSS/VA/probe, harness
Python, linker `cc`), regression test
`rss_capped_large_stdout_no_deadlock`. Detail: BUILD-REPORT §37.

**v2.1.6 — fix 3 MEDIUM re-audit v2.1.5:** test.sh Ctrl-C/TERM
nggak menghentikan stage (trap cleanup-only; lock hilang,
stage setsid orphan) → trap kill process group + tunggu mati
sebelum lock dilepas, exit 130/143, verbose stage ikut
bounded, env invalid loud, Rust ignored fail-gated. Recursion
fallback segfault kalau pthread_create gagal + stack host
kecil (budget asumsi 8 MiB) → inline budget dari
RLIMIT_STACK aktual (seperempat limit sejak v2.2.1, cap
7,5 MiB), pesan ke stderr, pthread_join dicek. Repeated use
tipe dalam kuadratik (full-clone resolve per statement) →
head-only resolution O(1); 5000-chain + 5000 use ~13-20 dtk
→ ~1,6 dtk. Detail: BUILD-REPORT §38.

**v2.2.0 — JSON dynamic value:** tipe JSON sendiri dari
`json_parse`, accessor `json_*` (kind/get/at/len/has/as_int/
as_string/as_bool/is_null/stringify), angka integer i64 saja
(fraksi/eksponen = parse error bersih), nesting limit 128,
RC tree shape 4/5, runtime C embedded yang di-link hanya kalau
dipakai. Sekalian fix portabilitas test recursion-fallback supaya
gate HP bisa hijau; MEDIUM v2.1.6 lain deferred saat itu
(BUILD-REPORT §39). HP v2.2.0 hijau 2026-12-19 tapi
green-but-skip-void (skip fallback senyap, kehitung passed);
re-audit PASS WITH WARNINGS.

**v2.2.1 — fix semua warnings:** A1 fallback dipaksa
portabel (`GRASS_NO_DEDICATED_STACK=1`, tanpa skip; test.sh
gagal kalau ada SKIP/ignored di mode apa pun, env `00`/
overflow ditolak sebelum stage jalan), J1 JSON hash-index
(parse/get/intern ~linear, seed acak per proses), F3 invalid
UTF-8 ditolak parser, 5 MEDIUM deferred beres (env
validation, verbose gate parity, fallback floor hilang +
budget seperempat RLIMIT_STACK, guard sebelum zeroing +
pre-call frame check, signature polimorfik dalam
terkompresi `Ty::Nest` instantiate O(1)). Detail:
BUILD-REPORT §40.

**v2.2.2 — phone gate red fix:** HP v2.2.1 merah 217/218
(tes fallback forced-inline mati sinyal tanpa output di
stack 32 KiB bionic). Budget inline seperdelapan
RLIMIT_STACK (headroom helper lebih besar); tes probe
program trivial per ukuran stack — assert clean-exit di
ukuran yang probe-nya bisa start, OUT-OF-CLAIM loud di
yang nggak bisa (di bawah startup floor platform, di luar
klaim, bukan skip senyap). Detail: BUILD-REPORT §41.

**v2.2.3 — fix warnings audit v2.2.2:** HP v2.2.2 hijau
genuine (512/1024 KiB; 32 KiB tak terbedakan di quiet).
Leak slots hash-index JSON >=16-key (index sekarang satu
alokasi, freed utuh oleh release; harness dapat 2 leak
shape >=16-key), bare `main` frame raksasa sekarang
ter-guard (wrapper/guard unconditional), OUT-OF-CLAIM +
asserted-count tampil di quiet gate, klaim near-floor
di-scope (probe lolos dekat floor tidak menjamin deep
run), occurs-check rantai dalam konkret di-cache.
Detail: BUILD-REPORT §42.

**v2.2.4 — timing-gate flake fix:** fresh-clone v2.2.3 merah
221/222 (`audit223_plain_deep_repeated_use_fast` full compile
11,48 dtk di bawah contention VM vs bound 10 dtk) dan gate HP
v2.2.3 merah 221/222 (screenshot 2026-12-19 21:14 WIB, tes
yang sama 17,63 dtk full compile di HP). Tes timing tipe-dalam
sekarang ngukur lex+parse+typecheck in-process, fase tempat
kuadratiknya hidup. HP v2.2.4 nggak pernah di-run. Detail:
BUILD-REPORT §43.

**v2.2.5 — plain-deep quadratic fix beneran:** re-audit v2.2.4
PASS WITH WARNINGS: occurs cache v2.2.3 dead code (`try_unify`
rebuild head tipe per call, element Rc selalu fresh, cache key
nggak pernah sama) dan slack gate timing nutupin kuadratiknya.
Fix: bind tipe original (identity-stable), branch max-var mati
dihapus, gate dikalibrasi ulang 20000x20000 deep < 3x shallow
+ 100ms min-of-3 — gagal di v2.2.4 (deep 3,00 dtk vs shallow
174ms), lolos setelah fix (deep ~130ms vs shallow ~114ms).
Detail: BUILD-REPORT §44.

**v2.2.6 — sibling quadratics:** HP v2.2.5 GREEN (screenshot
2026-12-19 23:46 WIB: Rust 222/0/0, Go 21, harness RSS
569/569, OUT-OF-CLAIM 32 KiB, fallback asserted 2/3).
Re-audit v2.2.5 PASS WITH WARNINGS: dua sibling kuadratik
(var-terminal repeated use; each-level-once ascending)
+ cache growth tanpa bound. Fix: suffix caching dengan
terminal variable (valid selama variabelnya unbound),
cache dibound 262.144 entri. Gate baru gagal di v2.2.5
(2,16 dtk vs 144ms; 1,16 dtk vs 105ms). Detail:
BUILD-REPORT §45.

**v2.3.0 — HTTP:** HP v2.2.6 GREEN (dilaporkan 2026-12-20:
Rust 224, Go 21, harness RSS 569/569, asserted 2/3);
re-audit v2.2.6 PASS WITH WARNINGS (3 LOW: count basi,
klaim O(1) tanpa scope bound, test stale-guard lemah).
Keputusan user: OpenSSL sistem (bukan BearSSL/curl),
plain http ditolak. `http_get`/`http_post_json` return
JSON {status,body}/{error}, bound 30 dtk/4 MiB/5 redirect,
body owned tidak di-intern, verifikasi sertifikat tidak
bisa dimatikan. Detail: BUILD-REPORT §46.

**v2.3.1 — fix gate HP v2.3.0:** gate merah 230/231
(http leak test RSS +9620 KB vs allowance 8192 KB).
Diagnosis: plateau bounded init OpenSSL/CA store dari
baseline pre-TLS + reparse bundle CA per fetch; bukan
leak unbounded (probe Linux flat fetch 100->1000).
Fix: satu SSL_CTX per proses (CA parse sekali, session
cache dibound 32), cap test leak 32768 KB (allowance
16 MB, sinyal leak 64 MB). Detail: BUILD-REPORT §47.

**v2.3.2 — fix LOW audit HTTP:** HP v2.3.1 GREEN
(screenshot 2026-12-20 17:15 WIB: Rust 231/0/0, Go 21,
harness RSS 569/569, asserted 2/3); re-audit permukaan
HTTP pertama PASS WITH WARNINGS, nol HIGH/MEDIUM, tujuh
LOW. Fix: permukaan env trust-anchor dinyatakan di
README, test leak HTTP enforce RSS di semua platform
(floor deteksi VA 20-24 MB), skema case-insensitive +
skema non-https ditolak, cap header menghitung status
line/interim/trailer, parsing respons strict (status,
CL, TE, chunk), static C LOW ditutup. Detail:
BUILD-REPORT §48.

**v2.4.0 — usable pack:** HP v2.3.2 GREEN (screenshot
2026-12-20 18:39 WIB: Rust 232/0/0, Go 21, harness RSS
569/569, asserted 2/3); re-audit v2.3.2 PASS WITH WARNINGS,
nol HIGH/MEDIUM, residual LOW parser (NUL bypass cap
header, CL wraparound). Keputusan user: lompat ke yang
langsung bisa dipakai. `args`/`env`/`read_file` (cap
4 MiB)/`write_file` (atomik temp+rename, cap 16 MiB)/
`sleep_ms` (clamp 60 dtk)/string builtins/`to_int` +
header HTTP custom (`http_get_h`/`http_post_json_h`,
Authorization dicopot di redirect beda origin), residual
LOW parser ditutup. Tanpa shell exec. Detail:
BUILD-REPORT §50.

**v2.4.1 — audit fix + speed:** HP v2.4.0 GREEN
(2026-12-21: Rust 238/0/0, Go 21, harness RSS 573/573,
asserted 2/3); audit PASS WITH WARNINGS, nol HIGH, dua
MEDIUM file (rename mengganti special file, FIFO read
block selamanya) + LOW (env/args UTF-8, Proxy-Authorization,
TE params, trim). Fix semua + paket speed terukur HP
(default thread/jobs 4, harness LPT, big-frame 20k,
sentinels shard x5). Detail: BUILD-REPORT §51.

**v3.0.0 — stable usable:** HP v2.4.1 MERAH (2026-12-21:
Rust 242/243, fallback near-floor flake 32 KiB di default
threads=4). Fix probe consistency (5/5 trivial sebelum size
near-floor di-assert; deep death re-probe + retry sekali;
probe inkonsisten = OUT-OF-CLAIM loud tidak terhitung,
probe reliable + death berulang = FAIL; 512 KiB selalu
assert) + deklarasi permukaan usable-pack stabil: grammar
+ builtin v2.4.0 adalah permukaan stabil, breaking change
hanya major baru, limit jujur tidak berubah. Tanpa fitur
baru. Detail: BUILD-REPORT §52.

**v3.1.0 — terminal identity:** satu bahasa visual (wordmark
`grass.`, rule, `[0x/04]` stage, palette calm green/sage/
muted/soft-red) di CLI + build-termux.sh + test.sh; warna
hanya tty, `NO_COLOR`/`TERM=dumb` dihormati, output pipe
plain identik makna, diagnostic dan output program tidak
pernah didekorasi, exit code tidak berubah. Presentasi
saja, tanpa perubahan grammar/builtin/semantik. Audit
v3.0.0 dikirim user 2026-12-21; HP v3.0.0 GREEN tercatat
(screenshot hijau ada di record). Detail: BUILD-REPORT §53.

**v3.2.0 — usability milestone 1:** contoh CLI nyata
`examples/monitor.grass` (flags manual, config JSON, HTTPS
dengan key dari env, state atomik, ringkasan, exit nonzero
saat gagal) ditulis dulu lawan bahasa v3.1.0; friksi yang
kebukti ditutup: `exit_code`, `eprint`, `now_ms`,
`to_string`, `split`, `join`, `list_dir`. Gap P0 tersisa
jujur di BUILD-REPORT §54 (substring, konstruktor JSON,
flag `--x=y`, path ops). Detail: BUILD-REPORT §54.

**v3.3.0 — string equality:** `==`/`!=` string adalah
byte equality persis (patch eksternal, diverifikasi +
probe adversarial); ordering string tetap error, operand
polimorfik yang cuma ketahuan di call site tetap ditolak.
monitor.grass melepas helper `eq()`. Detail: §55.

**v3.3.1 — audit LOWs:** pesan fatal runtime ke stderr,
parameter TE wajib `=value`, isatty beneran + PTY test,
caveat echo Authorization di monitor. HP v3.3.0 GREEN
scoped (21 Dec 09:52, 248/24/576 rss asserted 2/3).
Detail: §56.

**v3.4.0 — audit LOWs + substring/path:** ordering merged
pipe (print flush, fatal flush stdout sebelum stderr),
clippy `--all-targets` bersih, HP v3.0.0 GREEN tercatat;
builtin baru `substring`/`replace`/`path_join`/
`file_exists`/`mkdir`/`remove_file` (bound + limit di
README), monitor terima `--config=PATH`/`--state=PATH`.
Konstruktor JSON ditunda (alasan: §57). HP v3.4.0 belum
terverifikasi (expect banner v3.4.0, Rust 253, Go 25,
harness 578/578 rss). Detail: §57.

**v3.5.0 — cap F1 + logging/pipe:** cap 16 MiB ditegakkan
di semua branch `replace`/`path_join` (early return
termasuk) + sibling `trim`/`substring`/`split` (audit F1
v3.4.0); builtin baru `append_file` (O_APPEND, fsync, baru
0600, symlink ditolak, tidak atomik — dinyatakan),
`read_stdin` (semua stdin s.d. EOF, cap 4 MiB, error
value), `format_ms` (ISO-8601 UTC, tahun 0000–9999, di
luar itu fatal bersih). Monitor nulis baris log via
`append_file` + `format_ms`. Konstruktor JSON ditunda
lagi (alasan: §58). HP v3.5.0 belum terverifikasi (expect
banner v3.5.0, Rust 257, Go 25, harness 579/579 rss).
Detail: §58.

**v3.6.0 — CP1 error ergonomics:** empat keyword builtin
di atas error value yang sudah ada (`{"error": "msg"}`),
tanpa sintaks/tipe baru: `is_error(v)` (objek dengan entri
`"error"` string), `error_message(v)` (pesan atau `""`,
interned), `with_context(v, ctx)` (error baru
`{"error": "ctx: msg"}`, chaining outermost-first, cap
16 MiB; non-error/ctx kosong passthrough), `expect_ok(v,
ctx)` (passthrough, atau fatal bersih `grass: <ctx>:
<msg>` stderr exit 1). Monitor pakai
`is_error`/`with_context`/`error_message`, bentuk pesan
`monitor: ...` + exit 1 tidak berubah (`expect_ok`
sengaja tidak dipakai di sana). Alternatif Result/`?`,
exception, error code ditolak (alasan: §61). HP v3.6.0
belum terverifikasi (expect banner v3.6.0, Rust 262, Go
25, harness 582/582 rss). Detail: §61.

**v3.7.0 — CP2 konstruktor JSON:** delapan keyword builtin
`json_obj()`/`json_arr()`/`json_null()`/
`json_from_string(s)`/`json_from_int(n)`/`json_from_bool(b)`
plus `json_set(obj, key, val)`/`json_push(arr, val)` yang
FUNGSIONAL seperti `push`: return shallow copy, alias base
tidak berubah, self-store jadi DAG bukan cycle (mutasi
in-place ditolak, alasan §62). Bound sama dengan JSON yang
ada: depth hasil (edge ke leaf terdalam) cap 128 seperti
`json_parse`, string leaf/key cap 16 MiB; lewat bound atau
base salah kind = fatal bersih exit 1 nama builtin. Tanpa
cap jumlah elemen/entry (sama seperti parse/push/map),
copy O(children) jadi bangun berulang O(n^2) dinyatakan.
Monitor tetap splice teks state (format spasi-nya tidak
byte-identical dengan stringify kompak, §62). HP v3.7.0
belum terverifikasi (expect banner v3.7.0, Rust 267, Go
25, harness 585/585 rss). Detail: §62.

**v3.8.0 — CP3 modules/import lokal:** `import "lib.grass"`
di atas file (sebelum `fn` pertama) menggabungkan fungsi
dari file lokal; path relatif ke file pengimpor (absolut
lokal boleh), tanpa network/registry/search path.
Transitif, diamond merge sekali (canonical path), cycle =
error bersih dengan rantai file, modul tidak boleh punya
`fn main`, nama fungsi duplikat antar file = error yang
menyebut kedua file, diagnostic type menunjuk file asal
fungsi. Bound: depth 16, 64 file, 32 MiB/file, 64 MiB
total. Satu namespace datar (tanpa prefix/visibility) —
slice terkecil yang coherent, alasan §64. HP v3.8.0 belum
terverifikasi (expect banner v3.8.0, Rust 273, Go 25,
harness 585/585 rss). Detail: §64.

**v3.8.1 — fix MEDIUM+LOW audit CP3:** semua read file
compiler/CLI bounded + regular-file-only (import/entry/
policy/fmt FIFO atau symlink `/dev/zero` = diagnostic
bersih, bukan hang/OOM), C lint `-Werror`, cycle chain
canonical. HP v3.8.1 belum terverifikasi (expect banner
v3.8.1, Rust 274, Go 26, harness 585/585 rss). Detail: §65.

**v3.9.0 — CP4 biaya struktur data:** map >=16 entry dapat
hash index seeded (desain JSON runtime: seed per-proses dari
`/dev/urandom`, open addressing, load <=0.7; lookup/insert/
update/has rata-rata O(1), `del` tetap O(n) shift+rebuild,
urutan insertion tidak berubah); array dapat capacity word,
copy `push` alokasi 2x dan append in-place hanya kalau
refcount membuktikan tidak ada alias/pengamat lain
(`a = push(a, v)` amortized O(1), base ter-alias tetap copy
O(n)); concat/join/replace/path_join intern-adopt (satu copy
penuh hilang, loop concat tetap O(n^2) dinyatakan). Tanpa
perubahan sintaks/semantik. Diukur sebelum/sesudah lawan
metode baseline §59; rasio interleaved A/B audit CP4
(angka separate-run awal tidak reproducible, dikoreksi
§66): insert ~90x, lookup ~275x, push ~71x di n=10000,
concat ~1,0x (mechanism-only, tanpa klaim speedup). HP v3.9.0 belum
terverifikasi. Detail: §66.

**v3.10.0 — CP5 angka (float f64, bukan fixed-point):**
tipe skalar float IEEE-754 (literal `1.5`/`1e3`, aritmetika
`+ - * / %` fmod, perbandingan IEEE, unary `-`, print
deterministik shortest-round-trip), array/map homogen
float, int/float tidak pernah campur implisit (error
menyebut `to_float(...)`/`float_to_int(...)`, konversi
eksplisit: round-to-nearest / truncating-saturating),
pembagian nol float = inf/nan IEEE, literal overflow
ditolak bersih. JSON: fraksi/eksponen jadi kind float
terpisah (`2` vs `2.0`), `json_as_float`/`json_from_float`,
stringify roundtrip mempertahankan kind, accessor ketat
per kind dengan fix disebut. Representasi: bit f64 di word
skalar i64 yang sama, RC/layout/ABI tidak berubah; print
float + `%` saja yang link runtime C kecil + `-lm`.
Fixed-point helper ditolak (alasan §67). HP v3.10.0 belum
terverifikasi (expect banner v3.10.0, Rust 292, Go 26,
harness 614/614 rss). Detail: §67.

**v3.11.0 — CP6 testing/debugging:** `assert(cond, msg)`
gagal = stderr `grass: assertion failed at file:line: msg`
+ exit 1 (lokasi file asal, termasuk import);
`grass test [file-or-dir]` menjalankan `*_test.grass`
(non-rekursif, terurut, maks 256 file, timeout 30 dtk,
output tertangkap maks 64 KiB); `float_to_string(x)`
teks shortest-round-trip ter-intern. Fix LOW audit CP5:
rasio bench ROADMAP dikoreksi ke interleaved A/B, CI
C-lint glob semua `*_runtime.c`, diagnostic literal
tidak menyesatkan + echo terpotong. HP v3.11.0 belum
terverifikasi (expect banner v3.11.0, Rust 295, Go 27,
harness 615/615 rss). Detail: §68.

**v3.12.0 — CP7 tooling:** formatter diselesaikan
(`grass fmt` multi-file + direktori non-rekursif cap
256, `--check` melaporkan semua file belum terformat,
`grass fmt -` stdin→stdout buat hook editor, file tak
berubah tidak ditulis ulang) + highlighting vim/nano
di `editors/` (78 keyword lexer, digate tes Go lawan
`lexer.rs` supaya tidak drift). LSP ditolak: grassc
tanpa mode check-only (diagnostik per ketikan =
link binary tiap kali) dan hover/completion butuh
internal compiler yang belum diekspos; repl/watch/doc
juga ditolak (alasan §69). Fix LOW CP6: aritmetika
harness README corpus 73 (476+18+73+48=615), `grass
test` mengikuti symlink reguler + SKIP keras buat
yang rusak. HP v3.12.0 belum terverifikasi (expect
banner v3.12.0, Rust 295, Go 30, harness 615/615
rss). Detail: §69.

**v3.13.0 — CP8 ekosistem + fix CP7:** fix MEDIUM
audit CP7 (`grass fmt` menulis atomik temp+fsync+
rename, mode dipertahankan; write gagal = file
byte-identical + batch berhenti) dan LOW-nya
(expansion per-target tidak lagi abort, dedup
canonical, symlink dir/leaf konsisten, gate editor
dua arah, Skipf jadi Fatalf). CP8: `grass lock`
mem-pin entry + import transitif by sha256 ke
`grass.lock`, `grass verify` memeriksa drift secara
read-only (tidak menulis/compile/run); daftar file
dari loader grassc sendiri (`grassc deps`). Registry,
network fetch, semver resolution, manifest, dan
contract verifier ditolak/ditunda beralasan (§70).
**HP v3.13.0 GREEN** (screenshot 25 Des 2026 12:12
WIB: banner v3.13.0, Rust 296, Go 33, harness
615/615 rss, fallback 2/3, 32 KiB OUT-OF-CLAIM).
Detail: §70.

**v3.13.1 — fix LOW audit CP8, roadmap ditutup:**
rewrite `grass fmt` tidak lagi bisa lewat symlink
parent maupun trailing slash (`link/`), cek
read-only jadi kelas izin yang berlaku buat proses
ini (owner/group/other, bukan owner bit saja), sisa temp `.grass-tmp-*` saat
SIGKILL/power loss dinyatakan apa adanya, lockfile
dengan trailing garbage ditolak (tepat satu nilai
JSON), dan hitungan tes basi 325 dikoreksi jadi 330
(296 Rust + 34 Go). CP0–CP8 selesai dan ditutup di
sini; HP v3.13.1 belum terverifikasi (expect banner
v3.13.1, Rust 296, Go 34, harness 615/615 rss).
Detail: §71.

**v3.14.0 — fix LOW audit final + exec + terminal
style:** `grass fmt sublink/../real/...` tidak lagi
nulis tembus symlink (komponen path dinilai apa
adanya, `..` tidak menghapus nama symlink di
depannya); trade-off hardlink/xattr dinyatakan di
seksi fmt. `exec(cmd, args)` masuk sebagai keputusan
terpisah yang akhirnya diambil: argv array saja,
tidak ada bentuk shell-string di grammar, deadline
30 detik (process group di-kill), cap 4 MiB per
stream, kegagalan sebagai error value. Terminal
style tree + sprout buat report commands (TTY saja;
piped byte-identical kecuali `--pretty`; `--quiet`
menyimpan kegagalan saja; NO_COLOR/TERM=dumb
dihormati). 334 tes (298 Rust + 36 Go), harness
615/615. HP v3.14.0 GREEN (screenshot 26 Des 2026:
banner v3.14.0, Rust 298, Go 36, harness 615/615
rss). Detail: §72.

**v3.14.1 — fix LOW audit v3.14:** example exec yang
dikirim rusak sekarang compile dan semua example
digate tes compile; pelanggaran cap output exec
pertama yang mengklasifikasi kegagalan; TERM=dumb
menang atas `--pretty` buat header sprout; error
expansion fmt tampil sebagai baris tree, bukan tree
kosong; teks usage style dipadatkan. 336 tes
(298 Rust + 38 Go), harness 615/615. HP v3.14.1
belum terverifikasi (expect banner v3.14.1,
Rust 298, Go 38, harness 615/615 rss). Detail: §73.

**v3.15.0 — skip unchanged tests (Blood-inspired):**
`grass test` nge-skip test yang pass dan nggak berubah:
hash sha256 atas file test + semua import transitif
(closure `grassc deps`, sama kayak `grass lock`) +
versi grass + binary grassc + platform + cwd, dicatat
di `.grass-test-cache.json` di direktori yang dites.
Cuma pass yang dicatat, failure nge-evict entry, cache
corrupt = rerun semua, `--no-cache` nggak baca/nggak
nulis. Batas jujur: hash nutup source, bukan dunia —
test yang baca file/env/network/clock/exec wajib
`--no-cache`. 337 tes (298 Rust + 39 Go), harness
615/615. HP v3.15.0 belum terverifikasi (expect banner
v3.15.0, Rust 298, Go 39, harness 615/615 rss).
Detail: §74.

**v3.15.1 — fix 3 MEDIUM cache:** compile inputs ikut
ke-hash (binary grass, CC named+resolved, GRASS_GRASSC,
grass.policy di samping test), deps failure nge-evict,
run concurrent merge delta di bawah lock (nggak nulis
balik snapshot basi yang nge-resurrect entry ke-evict).
338 tes (298 Rust + 40 Go), harness 615/615. HP v3.15.1
belum terverifikasi (expect banner v3.15.1, Rust 298,
Go 40, harness 615/615 rss). Detail: §75.

**v3.16.0 — `clone()` + `json_del`:** deep copy
array/map/JSON, sharing di dalam value dipertahankan
(memo, DAG clone linear, nggak pernah tree-expanded),
nggak ada bagian copy yang alias original, capacity
dipertahankan; clone scalar/string compile error,
helper polymorphic clone container + scalar lewat.
`json_del(obj, key)` functional kayak `json_set`:
shallow copy tanpa entry, key hilang tetap copy,
urutan sisa dipertahankan, depth dihitung ulang.
341 tes (301 Rust + 40 Go), harness 618/618. HP v3.16.0
belum terverifikasi (expect banner v3.16.0, Rust 301,
Go 40, harness 618/618 rss). Detail: §76.

**v3.17.0 — LSP-lite:** `grass lsp` (stdio JSON-RPC,
Content-Length framing): initialize/shutdown/exit,
full-sync didOpen/didChange/didClose,
publishDiagnostics, hover, completion. Diagnostik
dari mode read-only baru `grassc diagnose <file>`
(source buffer unsaved via stdin, import relatif ke
path dokumen, lex/parse/merge/typecheck, JSON out —
nggak codegen/link/run/nulis file), jadi alasan
penolakan LSP di §69 (nggak ada check-only mode)
gugur. Go tetap shell, Rust tetap otak; hover/
completion dari tabel 81 keyword (tergate ke lexer
dua arah) + simbol deklarasi di dokumen terbuka
(scan terbatas, nggak scope/type-aware, simbol
import nggak ditawarkan). Bound dinyatakan: message
4 MiB, dokumen 1 MiB, 32 dokumen terbuka, 100
diagnostik/round, 128 completion, deadline diagnose
15 detik, URI `file://` saja, posisi UTF-16
(kolom grassc itu scalar Unicode 1-based, dikonversi
lewat teks baris). Scope ditolak dinyatakan:
definition/references/rename/formatting/code
action/workspace symbol, incremental sync, buffer
untitled. 348 tes (303 Rust + 45 Go), harness
618/618. HP v3.17.0 belum terverifikasi (expect
banner v3.17.0, Rust 303, Go 45, harness 618/618
rss). Detail: §77.

**v3.18.0 — contract verifier:** `grass verify-contract
<preview.json> [--yes]`, terakhir di antrian. Preview
offline read-only panggilan kontrak EVM yang diusulkan:
satu objek JSON strict (field tak dikenal/duplikat,
trailing data, dan field mirip secret — private key,
seed, password — ditolak keras; tool ini nggak pernah
memegang secret), `chain_id`, `to` (mixed-case wajib
checksum EIP-55 valid, alamat nol ditolak),
`value_wei` string desimal kanonis (ditampilkan juga
sebagai ether eksak), `function`+`args` dan/atau
`calldata` mentah (keduanya wajib sepakat byte-per-
byte; calldata yang diberikan didecode canonical-only
termasuk padding/offset), `gas_limit` opsional (dicek
terhadap minimum intrinsik), `expected_codehash` vs
`deployed_code` yang diberikan (dibandingkan lokal;
tanpa code dinyatakan NOT checked — nggak ada RPC).
Subset ABI: address, bool, uintN, intN, bytesN, bytes,
string, array satu dimensi elemen statis; tuple dan
array bersarang/dinamis ditolak, nggak ditebak.
Keccak-256 pure Go di CLI (stdlib saja), dipin vektor
dikenal. Preview selalu tampil penuh, plain,
deterministik (`--quiet` nggak menyembunyikan surface
keamanan); verdict butuh acknowledgement — ketik 6 hex
terakhir hash calldata di terminal, atau `--yes`
eksplisit buat script; non-terminal tanpa `--yes`
ditolak. Exit 0/1/2. Nggak pernah sign, nggak pernah
kirim: nggak ada wallet, RPC, atau jalur network.
354 tes (303 Rust + 51 Go), harness 618/618. HP
v3.18.0 GREEN scoped (2026-12-27: banner v3.18.0,
Rust 303, Go 51, harness 618/618 rss). Detail: §78.

**v3.18.1 — fix audit v3.18:** MEDIUM
`CACHE-CC-EMPTY-NORMALIZATION` ditutup: `CC=''`
(present-empty) nggak lagi ke-hash sebagai CC absent
— grassc menjalankan `""` dan link gagal, tapi cache
menormalisasi keduanya ke `cc` jadi CACHED nutupin
kegagalan linker. State env sekarang eksak
(absent vs present+value) buat semua variabel yang
ke-hash, dan environment driver/linker/loader
(PATH, TMPDIR, HOME, variabel search include/library
gcc/clang, config clang, LDEMULATION/GNUTARGET,
variabel loader, SOURCE_DATE_EPOCH,
GRASS_NO_DEDICATED_STACK) ikut ke-hash; variabel
make (CFLAGS dkk) sengaja nggak, driver cc nggak
membacanya. Tunggu lock cache dibatasi 5 detik:
holder macet = warning + cache nggak di-update,
nggak pernah nge-hang run. Klaim tes basi 348 di
README dikoreksi. 356 tes (303 Rust + 53 Go),
harness 618/618. HP v3.18.1 belum terverifikasi
(expect banner v3.18.1, Rust 303, Go 53, harness
618/618 rss). Detail: §79.

**v3.18.2 — fix audit v3.18.1:** LOW
`CACHE-DRIVER-ENV-DEPENDENCIES-OUTPUT` ditutup:
`DEPENDENCIES_OUTPUT`/`SUNPRO_DEPENDENCIES` ikut
ke-hash — gcc nulis file dependensi pas compile
runtime embedded dan gagal kalo path-nya nggak bisa
ditulis, tapi cache ngelaporin CACHED. Sekalian
sekelas: namespace env milik machinery
(`LD_`/`DYLD_`/`GCC_`/`CLANG_`/`CCC_`/`COLLECT_`/
`GLIBC_`/`MALLOC_`/`OPENSSL_`/`SSL_`/`LC_`/
`GRASS_`/`CCACHE_`/`SCCACHE_`/`DISTCC_`) ke-hash
per prefix, jadi sibling berikutnya nggak bisa
lolos dari daftar nama eksak; variabel eksak
ditambah (PREFIX + OpenSSL trust, LANG/LANGUAGE/TZ,
XDG_CONFIG_HOME, SDKROOT dkk, variabel runtime Go).
Domain hash naik ke `grass-test-cache-v4`. 357 tes
(303 Rust + 54 Go), harness 618/618. HP v3.18.2
belum terverifikasi (expect banner v3.18.2,
Rust 303, Go 54, harness 618/618 rss). Detail: §80.

**v3.19.0 — package registry local-first:** registry
itu direktori lokal berisi index `registry.json` +
file `.grass` yang dinamainya. `grass list` baca
index (default `./registry` / `$GRASS_REGISTRY`),
`grass add name@version [entry]` resolve exact
name@version lokal, verifikasi sha256 file vs index,
lalu pin name/version/path (relatif ke direktori
lock)/sha256 di `grass.lock` v2; `grass lock`
preserve pin, `grass verify` cek pin. Source
`import "math"` / `import "math@1.0.0"` di-resolve
grassc cuma lewat pin `grass.lock` terdekat di atas
file pengimpor, hash diverifikasi sebelum merge —
file package berubah = error compile, bukan substitusi
diam-diam. Versi exact x.y.z, nggak ada range/latest,
satu versi terpin per nama. Nggak ada jalur network:
registry URL ditolak, `--fetch` di-parse cuma buat
ditolak jelas. Contoh `examples/packages/`. 363 tes
(306 Rust + 57 Go), harness 618/618. HP v3.19.0 belum
terverifikasi (expect banner v3.19.0, Rust 306, Go 57,
harness 618/618 rss). Detail: §81.

**v3.20.0 — target WebAssembly (subset inti):**
`grass build --target wasm32` menghasilkan `.wasm` buat subset
inti: nilai int/bool/float/string, fungsi (rekursi + polimorfik
scalar/string), if/while/break/continue/return, print, dan
builtin len(string)/concat/contains/starts_with/to_string/
to_float/float_to_int/eprint/assert/exit_code. Array, map,
JSON, HTTP, for, indexing, dan builtin lain ditolak compile
dengan nama konstruknya + line/column, bukan didiamkan.
Cranelift itu compile wasm ke native, bukan emit modul, jadi
backend-nya encoder kecil tulis-sendiri (`compiler/src/wasm.rs`)
di atas HIR yang sama, tanpa dependency baru dan tanpa cc.
Modul export `memory` + `main`, import dari `env` cuma yang
dipakai program (print_*/eprint_string/assert_fail/exit_code/
fmod); nggak ada WASI. Contoh host Node:
`examples/wasm-host.mjs` + `examples/wasm.grass`. String
length-prefixed di linear memory, concat/to_string dari bump
allocator yang nggak pernah free (batasnya umur instance).
Beda dari native, dinyatakan: concat >16 MiB trap, rekursi
kelewat dalam trap stack host, `i64::MIN / -1` trap. Host
butuh WebAssembly 2.0 (trunc_sat + memory.copy). 368 tes
(309 Rust + 59 Go), harness 618/618. HP v3.20.0 belum
terverifikasi (expect banner v3.20.0, Rust 309, Go 59,
harness 618/618 rss). Detail: §82.

**v3.21.0 — REPL:** `grass repl` sesi interaktif di CLI Go
(`cmd/grass/repl.go`), tanpa parser/interpreter baru di Go dan
tanpa dependency baru. Sesi itu chunk sumber: import + definisi
fn di top level, statement di dalam `fn main()` hasil generate;
tiap chunk di-compile utuh lewat pipeline grassc yang sama di
temp dir. Bare expression di-echo via `print(...)`, input
multi-line lanjut selama kurung belum seimbang, command
`:help`/`:show`/`:clear`/`:quit`/`:exit`. Chunk statement juga
dijalankan; chunk fn/import cuma compile, jadi definisi fungsi
nggak menjalankan ulang statement lama. Batas jujurnya
dinyatakan di :help + README: menjalankan statement me-REPLAY
semua statement sebelumnya — output lama disuppress pakai
marker acak, tapi side effect (write/append file, HTTP, exec,
sleep) berulang tiap chunk statement berikutnya. Chunk yang
gagal compile / exit nonzero nggak masuk sesi; redefinisi fn
menggantikan yang lama; `return`/`exit_code` langsung di
statement ditolak karena mengakhiri semua replay berikutnya;
import file relatif ke cwd, import package terpin ditolak
(sesi compile di temp dir, jauh dari grass.lock); stdin piped
jalan tanpa prompt. Bounds: 64 KiB/line+chunk, 256 KiB +
4096 chunk/sesi, 1 MiB output/chunk, timeout compile/run 60s.
374 tes (309 Rust + 65 Go), harness 618/618. HP v3.21.0 belum
terverifikasi (expect banner v3.21.0, Rust 309, Go 65,
harness 618/618 rss). Detail: §83.

**v3.22.0 — watch mode:** `grass watch [--interval ms]
<file.grass>` di CLI Go (`cmd/grass/watch.go`), poll-based tanpa
dependency baru (jalan sama di Linux + Termux, tanpa daemon).
Set yang diawasi = entry + import transitif dari closure
`grassc deps` (list yang sama kayak `grass lock`, cap loader 64
file) + `grass.policy`/`grass.lock` di samping entry. Deteksi
perubahan pakai hash konten sha256 tiap poll (default 500ms,
bound 50..60000ms), bukan mtime: touch nggak rerun, edit
same-size/same-mtime rerun. Perubahan harus stabil 300ms
(debounce) sebelum rerun; revert di dalam window membatalkan.
Compile error dilaporkan dan watch lanjut polling; file
dihapus = error, direstore = rerun (set terakhir dipertahankan
selama deps gagal, deps di-retry maks 1x/detik cuma selama
program rusak, jadi import yang hilang lalu dibuat tetap
ketahuan). Program yang masih jalan dibunuh sebelum recompile:
SIGTERM ke process group (termasuk anak exec(), Linux/Termux),
grace 2 detik, lalu SIGKILL group, wait terakhir bounded —
yang jalan selalu hasil compile sukses terakhir dari source
sekarang; edit rusak = nggak ada yang jalan + error tampil,
bukan program basi. stdin program /dev/null (terminal milik
watch, read_stdin EOF), stdout/stderr passthrough, status
watch ke stderr, args() kosong kayak `grass run`. Ctrl-C exit
0, SIGTERM cleanup sama exit 143. Env (CC/GRASS_GRASSC) nggak
diawasi; grass.lock di parent dir nggak diawasi (file terpin
diawasi via closure). 380 tes (309 Rust + 71 Go), harness
618/618. HP v3.22.0 belum terverifikasi (expect banner
v3.22.0, Rust 309, Go 71, harness 618/618 rss). Detail: §84.

**v3.23.0 — VS Code grammar/extension:** extension
deklaratif di `editors/vscode/` (package.json kontribusi
bahasa `.grass`, grammar TextMate
`syntaxes/grass.tmLanguage.json`, language-configuration
komentar `#`/bracket/auto-closing/indentasi, snippets).
Tanpa `main`, tanpa TypeScript, tanpa dependency — nggak
ada kode extension yang jalan. Keyword/builtin di grammar
= 81 keyword lexer persis, digate dua arah sama kayak
vim/nano, plus gate manifest (path kontribusi ada, versi
sinkron sama CLI, deklaratif-only) dan snippet unik.
String cuma empat escape lexer (`\"` `\\` `\n` `\t`) yang
valid, escape lain ditandai illegal; angka int/float,
definisi + panggilan fn, operator, punctuation
block/array/parameter. Batas jujur: BELUM publish ke
Marketplace (install via `vsce package` jadi .vsix atau
copy folder ke `~/.vscode/extensions/zyel.grass-3.23.0`);
LSP-lite nggak ke-wire dari extension ini (VS Code butuh
client code buat itu, sengaja nggak dikirim — rute yang
dinyatakan: generic LSP client diarahkan ke `grass lsp`);
grammar TextMate itu pewarnaan pola, bukan parsing, dan
nggak ada integrasi VS Code yang diklaim teruji di luar
gate JSON/keyword/path. 382 tes (309 Rust + 73 Go),
harness 618/618. HP v3.23.0 belum terverifikasi (expect
banner v3.23.0, Rust 309, Go 73, harness 618/618 rss).
Detail: §85.

**v3.24.0 — namespace modules:** `import "lib.grass" as
lib` + `lib.fn(...)`, juga buat pinned package
(`import "math" as m`). Fungsi module namespaced nggak
masuk flat namespace (nama sama di dua module + entry
coexist), panggilan internal resolve ke fungsi sendiri
+ import-nya sendiri per bentuknya (flat dep / alias
sendiri), flat-import dep nggak ke-re-export lewat
alias. Flat import semantiknya persis sama: entry +
yang kejangkau flat-only = satu namespace, duplikat
error, transitive flat tetap bisa dipanggil
unqualified dari dalam closure itu. Satu file yang
kejangkau flat/alias/dua-duanya = satu instance
(mangling `grass.mod.<n>.<name>`, mustahil tabrakan
sama identifier user karena nggak ada `.`). Alias
bukan value; unknown alias/member + tabrakan alias
sama fn/variabel lokal = diagnostik bersih yang
nyebut fix-nya. `as` kontekstual, bukan keyword:
jumlah keyword tetap 81, editor/LSP list nggak gerak
(alias masuk simbol LSP + snippet importas + grammar
dot). Loading/bounds/cycle/pin/deps/lock/watch/wasm
gate perlakuin alias persis kayak flat; REPL nerima
import alias. 395 tes (320 Rust + 75 Go), harness
618/618. HP v3.24.0 belum terverifikasi (expect
banner v3.24.0, Rust 320, Go 75, harness 618/618 rss).
Detail: §86.

**v3.25.0 — doc generator:** `grass doc <file>
[-o out.md]` render Markdown API docs buat entry +
transitive imports (file list dari `grassc deps`,
jadi set yang didokumentasikan = set yang bakal
ke-compile; error sintaks/import = diagnostik biasa
sebelum ada yang ditulis). Read-only: nggak compile
ke binary, nggak jalanin apa-apa. Ekstraksi leksikal
dinyatakan apa adanya: import flat + `as alias`,
signature fn apa adanya (untyped), `main` ditandai
entry point, blok komentar `#` nempel di atas fn =
dokumentasinya (Grass nggak punya sintaks doc-comment,
itu konvensinya), teks komentar di-escape biar render
sebagai teks. `-o` nulis atomik, symlink leaf ditolak,
mode file lama dipertahankan. 398 tes (320 Rust +
78 Go), harness 618/618. HP v3.25.0 belum
terverifikasi (expect banner v3.25.0, Rust 320,
Go 78, harness 618/618 rss). Detail: §87. Antrean
pasca-v3.18 (registry, wasm, REPL, watch, VSCode,
namespace modules, doc) selesai.

**v3.25.1 — audit fix (4 MEDIUM + LOW):** anak
`exec()` nggak lagi kabur dari kill watch/REPL/test
(dulu process group sendiri, orphan ke init; sekarang
nempel group program + PDEATHSIG, timeout kill tree
via scan /proc); watch ngelihat repoint symlink import
(deps ngelaporin ejaan unresolved + state snapshot
termasuk identitas resolved); `grass doc -o` dan
`grass build -o` nolak nimpa source di closure input
(entry/import/hardlink); fixture test doc di-chmod
eksplisit (umask 077 Termux nggak lagi ngeblokir
suite). LOW: injeksi Markdown di path/komentar doc,
signature multiline nggak lagi hilang, gate VSCode
jadi allowlist entrypoint, duplicate JSON key ditolak
(lock/registry/cache/LSP), baris REPL pas 65536 byte
nggak lagi dibuang. 405 tes (321 Rust + 84 Go),
harness 618/618. HP v3.25.1 belum terverifikasi
(expect banner v3.25.1, Rust 321, Go 84, harness
618/618 rss). Detail: §88.

**v3.25.2 — audit fix (1 MEDIUM + LOW):** kill
process group eskalasi sampai group kosong, bukan
cuma sampai leader mati — grandchild depth-2 yang
trap SIGTERM sekarang kena SIGKILL, nggak orphan,
di rerun watch, SIGTERM watch, program exit sendiri,
dan sisa group test/REPL/LSP. LOW: newline di judul
doc (nama file) nggak bisa injeksi heading, komentar
di parameter list multiline nggak lagi nge-drop
param setelahnya, duplicate JSON key case-variant
(`Version` vs `version`) ditolak di trust boundary
yang sama + contract preview. 406 tes (321 Rust +
85 Go), harness 618/618. HP v3.25.2 belum
terverifikasi (expect banner v3.25.2, Rust 321,
Go 85, harness 618/618 rss). Detail: §89.

**v3.26.0 — cache object runtime C:** runtime C
embedded (json/http/sys/float/clone) nggak lagi
di-compile ulang tiap build. Object di-cache di
`$XDG_CACHE_HOME/grass/runtime-objects-v1` (fallback
`~/.cache/...`; `GRASS_RUNTIME_CACHE_DIR` override,
`GRASS_RUNTIME_CACHE=off` matiin). Key = hash source
runtime + versi grassc + platform + argv compile +
identitas `cc` (isi file resolved + probe
`--version`/`-dumpmachine`/`-print-search-dirs` +
subtool `cc1`/`as`) + environment driver (list yang
sama kayak test cache). Manifest di samping object
nyatet semua header yang dibaca compiler (depfile
`-MD`) + hash-nya, diverifikasi ulang tiap hit;
korupsi/mismatch = compile ulang, nggak pernah link
salah. Tulis atomik (temp+fsync+rename, object dulu
baru manifest), bounded 64 entry/128 MiB evict
tertua, semua kegagalan cache degrade ke compile
fresh. Limit jujur: direktori cache dipercaya kayak
`$HOME` (leaf dibuat 0700, symlink ditolak, tapi
writer yang udah bisa nulis di situ bisa nanam pair
object+manifest konsisten), wrapper compiler yang
dispatch dari state di luar env/probe yang di-hash
bisa ngalahin key. 414 tes (329 Rust + 85 Go),
harness 618/618. HP v3.26.0 belum terverifikasi
(expect banner v3.26.0, Rust 329, Go 85, harness
618/618 rss). Detail: §90.

**v3.27.0 — visibility modules:** `pub fn` export
dari file-nya. File dengan `pub` apa pun hanya
export yang `pub`; sisanya private — bisa dipanggil
di file sendiri, nggak masuk flat namespace, bukan
member alias, nggak pernah tabrakan antar-file, dan
shadow import exported bernama sama di file sendiri
aja. File tanpa `pub` sama sekali = legacy, export
semua persis kayak sebelumnya, modul lama nggak
perlu diubah. `pub` kontekstual kayak `as` (keyword
tetap 81, `fn pub()`/variabel `pub` tetap jalan),
`pub fn main` ditolak, diagnostik private nyebut
fix-nya, `grass doc` hanya list permukaan exported
file `pub`, REPL kenal chunk `pub fn`, LSP detail
`pub fn`. 418 tes (332 Rust + 86 Go), harness
618/618. HP v3.27.0 belum terverifikasi (expect
banner v3.27.0, Rust 332, Go 86, harness 618/618
rss). Detail: §92.

**v3.27.1 — phone RED fixes:** HP v3.27.0 merah
(Rust 330/332): satu fetch loopback transient gagal di
gate leak HTTP, dan `link()` ditolak SELinux
Android/Termux. Fix jujur: gate leak retry transport
error bounded tapi tetap 1000 body 64 KiB sukses yang
di-fetch + di-drop, server tes nggak mati kena accept
error transient, kegagalan RSS-capped nampilin
stderr-nya, sub-case hardlink OUT-OF-CLAIM (loud,
bukan skip) hanya di platform yang `link()`-nya
ditolak. 419 tes (333 Rust + 86 Go), harness 618/618.
HP v3.27.1 GREEN scoped (Rust 333, Go 86, harness
618/618 rss). Detail: §93.

**v3.27.2 — audit MEDIUM fixes:** flat import langsung
diikuti `pub fn` sekarang parse (entry + modul), dan
baris OUT-OF-CLAIM tes Go yang pass kelihatan di quiet
gate kayak stage Rust. 420 tes (334 Rust + 86 Go),
harness 618/618. HP v3.27.2 belum terverifikasi
(expect banner v3.27.2, Rust 334, Go 86, harness
618/618 rss). Detail: §94.

**v3.28.0 — VSCode LSP client:** extension sekarang
punya client LSP dependency-free (`extension.js`,
JSON-RPC manual) yang start `grass lsp` buat
diagnostics/hover/completion, cuma di trusted
workspace, tanpa shell. 421 tes (334 Rust + 87 Go),
harness 618/618. HP v3.28.0 belum terverifikasi
(expect banner v3.28.0, Rust 334, Go 87, harness
618/618 rss). Detail: §96.

**v3.29.0 — WASM full parity:** target wasm32 sekarang
compile seluruh bahasa (array/map/JSON/clone/string +
host-dependent builtins lewat kontrak `env` yang
diperluas), bukan subset inti lagi. Nilai `(word, tag)`,
runtime C freestanding di-compile offline jadi blob
embedded, di-tree-shake + di-merge encoder; build .wasm
di HP tetap tanpa clang/cc. Node host implement kontrak
penuh (fs/exec/HTTP curl) dengan limit dinyatakan. 424
tes (337 Rust + 87 Go), harness 618/618. HP v3.29.0
belum terverifikasi (expect banner v3.29.0, Rust 337,
Go 87, harness 618/618 rss). Detail: §97.

**v3.29.1 — CI flake fix:** run 52441542558 gagal satu
tes runtime-cache karena tes paralel mengubah env
GRASS_* di proses bersama, mengubah cache key di antara
dua build. Env sekarang child-only dan ada gate yang
melarang mutasi env global di source compiler. 425 tes
(338 Rust + 87 Go), harness 618/618. HP v3.29.1 belum
terverifikasi (expect banner v3.29.1, Rust 338, Go 87,
harness 618/618 rss). Detail: §99.

**v3.29.2 — audit fix:** gate env sekarang melarang
nama mutasinya however reached (glob/alias/renamed/C),
LSP server + client VS Code selamat dari broken pipe,
initialize strict, host Node wasm melaporkan trap satu
baris tanpa stacktrace. 425 tes (338 Rust + 87 Go),
harness 618/618. HP v3.29.2 belum terverifikasi (expect
banner v3.29.2, Rust 338, Go 87, harness 618/618 rss).
Detail: §100.

**v3.29.3 — residual audit fix:** gate env decode
string escapes, scan semua file di compiler/, dan
melarang primitive obfuscation-nya sendiri; LSP usage
selamat dari stderr tertutup, invalid UTF-8 jadi parse
error tanpa echo, validasi initialize lengkap untuk
field dikenal; host Node wasm melabeli kegagalan
trap/module/host. 425 tes (338 Rust + 87 Go), harness
618/618. HP v3.29.3 GREEN scoped (Rust 338, Go 87,
harness 618/618 rss). Detail: §101.

**v3.29.4 — fix-round audit fix:** gate env scan
direktori target bersarang, strip komentar sebelum
scan, semua delimiter makro, primitive sibling
dilarang, C ikut stripped-scan; subfield capability
LSP dicek bentuknya, stack overflow wasm dilabeli
trap, command report selamat dari pipe tertutup.
425 tes (338 Rust + 87 Go), harness 618/618. HP
v3.29.4 belum terverifikasi (expect banner v3.29.4,
Rust 338, Go 87, harness 618/618 rss). Detail: §102.

**Docs site (tanpa bump, §103):** panduan terstruktur di
`docs/` (getting started, language/automation guide,
examples, reference CLI/builtins/grammar, tooling, honest
limits, architecture) dirender Docsify tanpa build step
untuk GitHub Pages (source `main` + folder `/docs`,
`.nojekyll`); README tetap front page + record panjang.
425 tes (338 Rust + 87 Go), harness 618/618. Detail: §103.

**v3.29.5 — fix-round audit fix:** gate env jadi class
property (allowlist macro/attribute, keyword unsafe/
foreign dilarang, manifest allowlist, escape underscore
+ raw-string prefix dikenali, primitive ikut
stripped-scan); capability notebookDocument LSP dicek
bentuknya. 425 tes (338 Rust + 87 Go), harness 618/618.
HP v3.29.5 belum terverifikasi (expect banner v3.29.5,
Rust 338, Go 87, harness 618/618 rss). Detail: §104.

**v1.0.0 — rilis publik pertama + npm wrapper:** nomor versi
restart ke 1.0.0 di semua pin (CLI, grassc, VS Code, npm) tanpa
ubah grammar/semantik dari v3.29.5. `npx grass-lang` /
`npm install -g grass-lang`: wrapper dependency-free di `npm/`
download pair `grass`+`grassc` dari GitHub release versi sama,
verifikasi SHA256 lawan `SHA256SUMS`, cache di
`~/.cache/grass-lang/<versi>/<target>`. Target prebuilt:
linux-x64, linux-arm64, android-arm64 (Termux). Workflow
`.github/workflows/release.yml` jalan di tag `vX.Y.Z`, nolak
kalau tag != pin, build 3 archive + checksums, publish GitHub
release; npm publish manual sesudah release ada. 425 tes
(338 Rust + 87 Go), harness 618/618. HP v1.0.0 belum
terverifikasi (expect banner v1.0.0, Rust 338, Go 87,
harness 618/618 rss). Detail: §105.

**v1.1.0 — P0.1 memory runtime:** allocator WASM bukan bump
lagi: boundary-tag free-list (split/coalesce, double-free
ditolak), arena mark/reset buat host reset antar frame/call,
stats `grass_memory_*`, temporaries runtime di-free dan
dipakai ulang. Stress test 200k alloc/free + 20k arena frame
bounded. 426 tes (339 Rust + 87 Go), harness 618/618. HP
v1.1.0 belum terverifikasi (expect banner v1.1.0, Rust 339,
Go 87, harness 618/618 rss). Detail: §106.

**v1.2.0 — P0.2 math stdlib:** builtin `pow sqrt log exp
floor ceil round abs min max sin cos tan atan2` + konstanta
`PI`/`E` (keyword 81→97, editors/LSP ikut). Native libm,
WASM instruksi f64 + host `Math.*`; exact buat
sqrt/floor/ceil/round/abs/min/max, transcendentals dalam
beberapa ulp antar target. 428 tes (341 Rust + 87 Go),
harness 618/618. HP v1.2.0 belum terverifikasi (expect
banner v1.2.0, Rust 341, Go 87, harness 618/618 rss).
Detail: §107.

**v1.3.0 — P0.3 WASM FFI:** `pub fn` entry-file diexport
bare name dari modul wasm; `grass_abi_version()` = 1 +
manifest JSON signature; int/float/bool/string/json
crossing ((ptr,len) buffer, copy-in, arena-owned copy-out),
`grass_init`, invalid bytes trap + `grass_last_error_*`.
429 tes (342 Rust + 87 Go), harness 618/618. HP v1.3.0
belum terverifikasi (expect banner v1.3.0, Rust 342, Go 87,
harness 618/618 rss). Detail: §108.

**v1.3.1 — audit fix round:** pin hash arsip di paket npm +
marker cache terikat (planted/symlink ditolak), workflow
release test/build/publish terpisah tanpa clobber, packager
validasi ELF, FFI inbound bounds + bool normalisation,
env-gate qualified/alias/unicode/dotted-key, LSP depth-2,
docs counts. 429 tes (342 Rust + 87 Go), harness 618/618.
HP v1.3.1 GREEN scoped (screenshot 2027-01-02: Rust 342,
Go 87, harness 618/618 rss, fallback 2/3, OUT-OF-CLAIM
terlihat). Detail: §109.

**v1.3.2 — audit fix round:** pin hash kedua binary di
paket npm (informed cache plant ditolak; marker bukan
otoritas), gate prepublish menolak pin kosong/tidak
lengkap, workflow release menghasilkan pinned-hashes.json,
env-gate parse attribute path utuh + derive list + use
statement utuh (glob/alias/raw-ident siblings). 429 tes
(342 Rust + 87 Go), harness 618/618, npm 10/10. HP v1.3.2
belum terverifikasi (expect banner v1.3.2, Rust 342, Go
87, harness 618/618 rss). Detail: §110.

**v1.3.3 — audit fix round:** env-gate tidak lagi percaya
decoy local enum untuk glob (cuma `super::*`; variant
import eksplisit), prepack pin-gate, hash cache size-capped
via descriptor, re-verify pair sebelum spawn. 429 tes
(342 Rust + 87 Go), harness 618/618, npm 10/10. HP v1.3.3
belum terverifikasi (expect banner v1.3.3, Rust 342, Go
87, harness 618/618 rss). Detail: §111.

**v1.4.0 — deterministic RNG:** `rng_seed`/`rng_next`/
`rng_range`/`rng_float`, splitmix64 seed eksplisit,
save/restore state, kontrak deterministic native/WASM,
golden test + replay initial state + actions 10.000 tick
economy/combat. 431 tes (344 Rust + 87 Go), harness
618/618, npm 10/10. HP v1.4.0 belum terverifikasi (expect
banner v1.4.0, Rust 344, Go 87, harness 618/618 rss).
Detail: §112.

**Yang belum:** verifikasi HP v1.4.0; tag + GitHub release +
copy pinned-hashes + npm publish (manual, belum dilakukan);
optimasi elisi retain/release (belum perlu);
hapus elemen array JSON (belum diputuskan).

## 6. Grass IR & Lowering (`compiler/src/ir.rs`) — ⚠️ Separuh

**Yang ada:** menurunkan AST menjadi Grass IR (daftar instruksi flat
dengan stack slot per fungsi).

**Yang belum ada:**

- **CFG/SSA.** IR saat ini bukan Control Flow Graph / SSA form.
- **Penyisipan retain/release deterministik ✅ sejak v2.0.0:**
  `rc.rs` menurunkan HIR langsung ke IR dengan instruksi
  Retain/Release (kondisional per shape tag untuk nilai tak
  terbukti; depth tag v2.0.0 digeneralisasi di v2.1.0); slot yang
  di-release di-null-kan supaya re-entry loop tidak release dua
  kali.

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
- **v2.0.0 — Reference counting.** ✅ 16 Des 2026. Model ownership
  diganti total (lihat tahap 5); grammar byte-for-byte sama, dialog
  inert. Detail: BUILD-REPORT §29.
- **v2.0.1–v2.0.2 — Fix phone/harness.** ✅ 16–18 Des 2026.
  Leak-cap RSS fallback untuk Termux, trap-exit per arsitektur.
- **v2.1.0 — Maps.** ✅ 18 Des 2026 (218 tes + harness 500).
  Perubahan grammar pertama sejak freeze v1.0.0, minor bump.
  Kunci string, nilai homogen, has/del, iterasi urutan insertion,
  RC penuh (shape tag, kunci disalin + di-intern).
  Detail: BUILD-REPORT §32.
- **v2.1.1 — Quiet test.sh.** ✅ 18 Des 2026. Phone terverifikasi
  (197 Rust + 21 Go, harness 500/500 RSS). Detail: §33.
- **v2.1.2 — Fix audit v2.1 (F1/RC-1/F2/RC-3).** 18 Des 2026
  (222 tes + harness 529). Audit v2.1 REJECT; fix test-first,
  fail-at-base di BUILD-REPORT §34 + commit lokal `841f492`
  (snapshot-push GitHub title-only, body tidak ikut). Re-audit
  PASS WITH WARNINGS.
- **v2.1.3 — Fix warnings re-audit v2.1.2.** 18 Des 2026
  (224 tes + harness 529). Compile-time polynomial, guard
  rekursi, harness flake, pointer docs D1. Phone belum
  verifikasi, re-audit berikutnya. Detail: BUILD-REPORT §35.
- **Setelah v0.5 (diparkir, bukan janji):**
  - `|>` pipeline + lambda, lalu `?` error propagation + `match`
    dengan `Ok`/`Err` (dari proposal Native Expression v0).
  - Built-in JSON/HTTP fetch, lalu contract/tx verifier — supaya Grass
    bisa dipakai menulis autonomous agent script langsung di Termux.
    Urutan dependensinya: collections ✅ → maps ✅ (v2.1.0) → audit
    independen fondasi → keputusan nilai heterogen → HTTP client +
    TLS di Android → JSON parse → verifier (eth_call + decode ABI). Garis keamanan:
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

**CP0 — Foundation freeze (docs only, v3.5.0 tetap):**
fondasi dibekukan apa adanya sebelum CP1. Tanpa fitur,
tanpa bump versi (docs-only tidak mengubah yang bisa
diamati program; perubahan kode berikutnya bump sesuai
jenisnya). Baseline: lokal `90f0e34`, remote GitHub
`8cdc112` (snapshot, isi sama, SHA beda), 282 tes
(257 Rust + 25 Go), harness 579/579. Deviasi dari
baseline v3.4.0 eksplisit: v3.5.0 = fix cap F1 +
append_file/read_stdin/format_ms, bukan v3.4.0 + docs.
Known issues terbuka: HP v3.4.0/v3.5.0 NOT VERIFIED
(green terakhir v3.3.0 scoped), JSON parse-only, tanpa
modules/float/shell/Result-`?`, map O(n), push/concat
berulang O(n^2), intern table tidak pernah dibebaskan,
append tidak atomik. Benchmark baseline terukur +
metode di BUILD-REPORT §59 (compile hello 52.8 ms,
monitor 723.7 ms karena runtime C per program, run
sieve 2.30 ms/exec termasuk startup; VM x86_64, bukan
klaim performa, bukan angka HP).

Roadmap usability CP0–CP8 (yang sudah jadi tidak
diulang): CP0 freeze ini; CP1 error ergonomics ✅ v3.6.0
(context/propagation di atas error value, §61); CP2
konstruktor JSON ✅ v3.7.0 (fungsional shallow-copy,
ownership diputuskan di §62);
CP3 modules/import lokal Termux ✅ v3.8.0
(`import "lib.grass"`, §64); CP4 biaya struktur
data ✅ v3.9.0 (hash index map, capacity push,
diukur lawan §59, §66);
CP5 keputusan angka ✅ v3.10.0 (float f64, bukan
fixed-point, termasuk angka JSON kind float, §67);
CP6 testing/debugging ✅ v3.11.0
(`assert(cond, msg)` ber-lokasi file:line, `grass test`
runner `*_test.grass`, `float_to_string`, §68); CP7 tooling ✅ v3.12.0
(formatter multi-target/stdin + highlighting vim/nano
tergate keyword lexer, LSP ditolak beralasan, §69);
CP8 ekosistem ✅ v3.13.0 (lockfile dependensi lokal
+ verifier read-only `grass lock`/`grass verify`,
registry/network ditolak beralasan, §70). CP0–CP8
selesai dan ditutup v3.13.1 (fix LOW audit CP8,
HP v3.13.0 GREEN, §71).
