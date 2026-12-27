// The REPL (v3.21): `grass repl`.
//
// Grass is compiled, and this CLI deliberately has no parser and no
// interpreter, so the REPL is a session of source chunks, not a live
// process. Each accepted chunk is appended to the session — imports
// and fn definitions at top level, statements inside a generated
// `fn main()` — and the whole session is compiled through the same
// grassc pipeline `grass run` uses, in a temp dir. A statement chunk
// also runs the compiled program; an import/fn chunk is compile-only,
// so defining a function never re-runs earlier statements.
//
// The honest cost of that design, stated in :help and the README:
// running a statement REPLAYS every earlier statement. Their stdout
// and stderr are suppressed (a random marker printed between the old
// statements and the new chunk; only output after the marker is
// shown), but their side effects are not: a write_file, append_file,
// http_post, exec, or sleep in an earlier chunk happens again on
// every later statement chunk. There is no way around that without
// an interpreter or a persistent process with serializable state,
// and pretending otherwise would be the kind of hidden cost Grass
// exists to refuse. Keep side-effecting chunks for last, or use
// `grass run` on a file.
//
// A chunk joins the session only after it compiles and (for
// statements) runs to exit 0. A failed chunk changes nothing in the
// session — but its own side effects, if it got far enough to make
// any, already happened and are not rolled back. Redefining a
// function replaces the old definition (and replay then uses the new
// one for earlier statements too); redeclaring a variable is the
// compiler's error, exactly as in a file — assign with `=` instead.
//
// Classification is a bounded lexical scan, not a parser (the LSP
// shell has the same shape): grassc decides validity of everything
// submitted. The scan only decides where a chunk goes (top level vs
// main) and whether a bare expression is echoed via print(...).
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"strings"
	"syscall"
	"time"
)

// REPL bounds. A session is recompiled whole on every chunk, so the
// caps are also what keeps each chunk's compile time sane on a phone.
const (
	replMaxLineBytes    = 64 * 1024
	replMaxChunkBytes   = 64 * 1024
	replMaxSessionBytes = 256 * 1024
	replMaxChunks       = 4096
	replMaxOutputBytes  = 1024 * 1024
	replCompileTimeout  = 60 * time.Second
	replRunTimeout      = 60 * time.Second
)

const replHelp = `grass repl — a session of Grass chunks, compiled whole each time.

Type a statement, a bare expression (echoed via print), an
import "lib.grass" (or import "lib.grass" as lib, then
lib.fn(...)), or a fn definition. Multi-line input
continues while braces/parens/brackets are unbalanced; keep
"} else {" on one line. Commands:
  :help         this text
  :show         the generated program the session compiles to
  :clear        forget imports, functions and statements
  :quit, :exit  leave (EOF / Ctrl-D also leaves)

How it works, honestly: Grass is compiled, so each statement
chunk recompiles and RE-RUNS the whole session. Earlier
statements' output is suppressed, but their side effects
repeat — write_file, append_file, HTTP, exec and sleep in an
earlier chunk happen again on every later statement. Defining
a fn or import only compiles; it does not re-run anything.
A chunk that fails to compile or exits nonzero is not added
to the session (side effects it already made are not undone).
Redefining a fn replaces it; redeclaring a variable is an
error, assign with = instead. Direct return and exit_code
are refused: they would end every later replay. File imports
resolve relative to the current directory; pinned-package
imports are not supported in the REPL. read_stdin sees EOF
and args() is empty: stdin belongs to the REPL.

Bounds: 64 KiB per line and per chunk, 256 KiB and 4096
chunks per session, 1 MiB of shown output per chunk, 60s to
compile and 60s to run a chunk. Ctrl-C during a chunk cancels
that chunk; at the prompt it exits. The exit code is 1 if
any chunk failed during the session, else 0.
`

type replKind int

const (
	replImport replKind = iota
	replFn
	replStmt
)

// replEntry is one committed (or candidate) chunk in generated form:
// imports already absolutized, bare expressions already wrapped in
// print(...). lineOffset is how many generated lines precede the
// user's first line (1 for the print( wrapper), for diagnostics.
type replEntry struct {
	kind       replKind
	name       string // fn name or import path; "" = append-only
	src        string
	lineOffset int
}

// replResult is one compile (+ optional run) of a generated session.
type replResult struct {
	stdout       string // after the marker only
	stderr       string
	stdoutTail   string // pre-marker tail, for replay-failure diagnosis
	stderrTail   string
	markerFound  bool
	stdoutTrunc  bool
	stderrTrunc  bool
	diags        []diagnostic
	exitCode     int
	err          error // timeout, interrupt, or infrastructure failure
	interrupted  bool
	timedOut     bool
	compilePhase bool
}

// replRunFunc compiles src and, when execute is true, runs it,
// returning only the output after marker on each stream.
type replRunFunc func(src string, execute bool, marker string) replResult

type replSession struct {
	imports []replEntry
	fns     []replEntry
	stmts   []replEntry
	failed  bool
	out     io.Writer
	errOut  io.Writer
	runner  replRunFunc
}

func (s *replSession) entries() int {
	return len(s.imports) + len(s.fns) + len(s.stmts)
}

func replSessionBytes(lists ...[]replEntry) int {
	n := 0
	for _, list := range lists {
		for _, e := range list {
			n += len(e.src) + 1
		}
	}
	return n
}

// prospective returns the session lists as they would look with
// candidate committed, plus candidate's index in its list. The
// session itself is untouched until the candidate succeeds.
func (s *replSession) prospective(c replEntry) (imports, fns, stmts []replEntry, index int) {
	imports = append([]replEntry(nil), s.imports...)
	fns = append([]replEntry(nil), s.fns...)
	stmts = append([]replEntry(nil), s.stmts...)
	switch c.kind {
	case replImport:
		index = len(imports)
		imports = append(imports, c)
	case replFn:
		if c.name != "" {
			for i, e := range fns {
				if e.name == c.name {
					fns[i] = c
					return imports, fns, stmts, i
				}
			}
		}
		index = len(fns)
		fns = append(fns, c)
	default:
		index = len(stmts)
		stmts = append(stmts, c)
	}
	return imports, fns, stmts, index
}

// build renders the generated program. When marker is non-empty it
// is printed (stdout) and eprinted (stderr) between the committed
// statements and a candidate statement, so replay output can be
// separated from new output. candidateKind/Index locate the
// candidate chunk for diagnostic line mapping; index -1 means no
// candidate (:show). Returns the source and the 1-based generated
// line where the candidate's own first line sits, plus its line
// count (0 when there is no candidate).
func replBuild(imports, fns, stmts []replEntry, candKind replKind, candIndex int, marker string) (string, int, int) {
	var b strings.Builder
	line := 1
	candStart, candLines := 0, 0
	add := func(src string) (int, int) {
		start := line
		b.WriteString(src)
		if !strings.HasSuffix(src, "\n") {
			b.WriteString("\n")
		}
		n := strings.Count(src, "\n")
		if !strings.HasSuffix(src, "\n") {
			n++
		}
		line += n
		return start, n
	}
	add("# Generated by grass repl from the session chunks.\n")
	for i, e := range imports {
		start, n := add(e.src)
		if candKind == replImport && i == candIndex {
			candStart, candLines = start+e.lineOffset, n-e.lineOffset
		}
	}
	for i, e := range fns {
		start, n := add(e.src)
		if candKind == replFn && i == candIndex {
			candStart, candLines = start+e.lineOffset, n-e.lineOffset
		}
	}
	add("fn main() {\n")
	// The marker goes before a candidate statement and after every
	// committed one. With no candidate statement it is simply the
	// last thing in main, which also keeps main non-empty when the
	// session has no statements yet (grammar: main needs >= 1).
	markerBefore := len(stmts)
	if candKind == replStmt && candIndex >= 0 {
		markerBefore = candIndex
	}
	for i, e := range stmts {
		if marker != "" && i == markerBefore {
			add("print(\"" + marker + "\")\n")
			add(marker + " := eprint(\"" + marker + "\")\n")
		}
		start, n := add(e.src)
		if candKind == replStmt && i == candIndex {
			candStart, candLines = start+e.lineOffset, n-e.lineOffset
		}
	}
	if marker != "" && markerBefore >= len(stmts) {
		add("print(\"" + marker + "\")\n")
		add(marker + " := eprint(\"" + marker + "\")\n")
	}
	if marker == "" && len(stmts) == 0 {
		add("print(\"\")  # repl placeholder: main needs a statement\n")
	}
	add("}\n")
	return b.String(), candStart, candLines
}

func (s *replSession) show() string {
	if s.entries() == 0 {
		return "(empty session)\n"
	}
	src, _, _ := replBuild(s.imports, s.fns, s.stmts, replStmt, -1, "")
	return src
}

// submit compiles (and for statements runs) one chunk and commits
// it to the session only on success.
func (s *replSession) submit(chunk string) {
	entry, err := classifyReplChunk(chunk)
	if err != nil {
		fmt.Fprintf(s.errOut, "grass repl: %v\n", err)
		s.failed = true
		return
	}
	if entry.kind == replImport {
		for _, e := range s.imports {
			if e.name == entry.name {
				return // already imported; importing again is a no-op
			}
		}
	}
	imports, fns, stmts, index := s.prospective(entry)
	if n := replSessionBytes(imports, fns, stmts); n > replMaxSessionBytes {
		fmt.Fprintf(s.errOut, "grass repl: session would be %d bytes (limit %d); chunk not added (:clear to start over)\n", n, replMaxSessionBytes)
		s.failed = true
		return
	}
	if total := len(imports) + len(fns) + len(stmts); total > replMaxChunks {
		fmt.Fprintf(s.errOut, "grass repl: session chunk limit %d reached; chunk not added (:clear to start over)\n", replMaxChunks)
		s.failed = true
		return
	}
	execute := entry.kind == replStmt
	marker := ""
	if execute {
		marker = replMarker()
	}
	src, candStart, candLines := replBuild(imports, fns, stmts, entry.kind, index, marker)
	res := s.runner(src, execute, marker)
	if len(res.diags) > 0 {
		s.renderDiags(res.diags, src, chunk, candStart, candLines)
		s.failed = true
		return
	}
	if execute {
		io.WriteString(s.out, res.stdout)
		io.WriteString(s.errOut, res.stderr)
		if res.stdoutTrunc {
			fmt.Fprintf(s.errOut, "grass repl: stdout truncated at %d bytes\n", replMaxOutputBytes)
		}
		if res.stderrTrunc {
			fmt.Fprintf(s.errOut, "grass repl: stderr truncated at %d bytes\n", replMaxOutputBytes)
		}
	}
	if res.err != nil {
		phase := "run"
		if res.compilePhase {
			phase = "compile"
		}
		switch {
		case res.interrupted:
			fmt.Fprintf(s.errOut, "grass repl: chunk interrupted during %s; not added to the session\n", phase)
		case res.timedOut:
			fmt.Fprintf(s.errOut, "grass repl: chunk timed out during %s; not added to the session\n", phase)
		default:
			fmt.Fprintf(s.errOut, "grass repl: %v; chunk not added to the session\n", res.err)
		}
		s.failed = true
		return
	}
	if execute && !res.markerFound {
		// The replay of earlier statements ended the process before
		// the new chunk ran: an earlier chunk reached exit_code (via
		// a function), asserted, or crashed on replay. Show the
		// replay's stderr tail, which usually says why.
		io.WriteString(s.errOut, res.stderrTail)
		fmt.Fprintf(s.errOut, "grass repl: replaying earlier statements ended the program (exit %d) before this chunk ran; chunk not added. An earlier chunk may call exit_code or now fail on replay — :clear to start over\n", res.exitCode)
		s.failed = true
		return
	}
	if execute && res.exitCode != 0 {
		fmt.Fprintf(s.errOut, "grass repl: chunk exited with code %d; not added to the session (side effects it already made are not undone)\n", res.exitCode)
		s.failed = true
		return
	}
	s.imports, s.fns, s.stmts = imports, fns, stmts
}

// renderDiags prints grassc diagnostics with chunk-relative line
// numbers when the error is in the chunk just typed, and generated
// session lines otherwise (a redefinition breaking an earlier
// statement, an error inside an imported file keeps its own path).
func (s *replSession) renderDiags(diags []diagnostic, src, chunk string, candStart, candLines int) {
	srcLines := strings.Split(src, "\n")
	chunkLines := strings.Split(strings.TrimRight(chunk, "\n"), "\n")
	for _, d := range diags {
		switch {
		case d.Line >= candStart && d.Line < candStart+candLines && candStart > 0:
			rel := d.Line - candStart + 1
			fmt.Fprintf(s.errOut, "repl:%d:%d: error: %s\n", rel, d.Column, d.Message)
			if rel >= 1 && rel <= len(chunkLines) {
				text := strings.TrimRight(chunkLines[rel-1], " \t\r")
				fmt.Fprintf(s.errOut, "  %s\n", text)
				col := d.Column
				if col < 1 {
					col = 1
				}
				fmt.Fprintf(s.errOut, "  %s^\n", strings.Repeat(" ", caretOffset(text, col)))
			}
		case d.Line > 0 && (d.File == "" || strings.HasSuffix(d.File, "session.grass")):
			fmt.Fprintf(s.errOut, "error: %s (generated session line %d; :show prints the session)\n", d.Message, d.Line)
			if d.Line <= len(srcLines) {
				fmt.Fprintf(s.errOut, "  %s\n", strings.TrimRight(srcLines[d.Line-1], " \t\r"))
			}
		case d.Line > 0:
			fmt.Fprintf(s.errOut, "%s:%d:%d: error: %s\n", d.File, d.Line, d.Column, d.Message)
		default:
			fmt.Fprintf(s.errOut, "error: %s\n", d.Message)
		}
	}
}

func replMarker() string {
	var buf [8]byte
	if _, err := rand.Read(buf[:]); err != nil {
		return fmt.Sprintf("__grass_repl_%d_%d__", os.Getpid(), time.Now().UnixNano())
	}
	return "__grass_repl_" + hex.EncodeToString(buf[:]) + "__"
}

// ---- chunk classification (lexical scan only; grassc validates) ----

// stripReplStringsComments blanks string contents and comments,
// preserving length and newlines, so keyword scans never match
// inside a literal or a comment.
func stripReplStringsComments(src string) string {
	out := []byte(src)
	for i := 0; i < len(out); i++ {
		switch out[i] {
		case '"':
			out[i] = ' '
			for i++; i < len(out); i++ {
				c := out[i]
				if c != '\n' {
					out[i] = ' '
				}
				if c == '\\' && i+1 < len(out) {
					i++
					if out[i] != '\n' {
						out[i] = ' '
					}
					continue
				}
				if c == '"' || c == '\n' {
					break
				}
			}
		case '#':
			for ; i < len(out) && out[i] != '\n'; i++ {
				out[i] = ' '
			}
			i--
		}
	}
	return string(out)
}

func isReplIdentStart(c byte) bool {
	return c == '_' || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')
}

func isReplIdentChar(c byte) bool {
	return isReplIdentStart(c) || (c >= '0' && c <= '9')
}

// replIdents lists identifier tokens in stripped source, in order.
func replIdents(stripped string) []string {
	var idents []string
	for i := 0; i < len(stripped); i++ {
		if !isReplIdentStart(stripped[i]) {
			continue
		}
		j := i
		for j < len(stripped) && isReplIdentChar(stripped[j]) {
			j++
		}
		idents = append(idents, stripped[i:j])
		i = j - 1
	}
	return idents
}

// replBalance is the net open-bracket count ({, (, [) outside
// strings and comments. Positive means multi-line input continues;
// negative is submitted as-is for grassc to diagnose.
func replBalance(src string) int {
	stripped := stripReplStringsComments(src)
	n := 0
	for i := 0; i < len(stripped); i++ {
		switch stripped[i] {
		case '{', '(', '[':
			n++
		case '}', ')', ']':
			n--
		}
	}
	return n
}

// meaningfulReplText drops leading blank and comment-only lines.
func meaningfulReplText(chunk string) string {
	lines := strings.Split(chunk, "\n")
	for len(lines) > 0 {
		t := strings.TrimSpace(lines[0])
		if t == "" || strings.HasPrefix(t, "#") {
			lines = lines[1:]
			continue
		}
		break
	}
	return strings.Join(lines, "\n")
}

func classifyReplChunk(chunk string) (replEntry, error) {
	meaningful := meaningfulReplText(chunk)
	trimmed := strings.TrimSpace(meaningful)
	if trimmed == "" {
		return replEntry{}, fmt.Errorf("empty chunk")
	}
	idents := replIdents(stripReplStringsComments(meaningful))
	first := ""
	if len(idents) > 0 {
		first = idents[0]
	}
	// Only treat a leading keyword as the chunk kind when it really
	// is the first token (not, say, a string literal first).
	leadsWith := func(word string) bool {
		return first == word && strings.HasPrefix(trimmed, word) &&
			(len(trimmed) == len(word) || !isReplIdentChar(trimmed[len(word)]))
	}
	// `pub fn` (v3.27) is a fn chunk too; the name sits
	// one ident later. A bare `pub` not followed by `fn`
	// stays a statement/expression, as in the language.
	pubFn := leadsWith("pub") && len(idents) > 1 && idents[1] == "fn"
	switch {
	case leadsWith("import"):
		return classifyReplImport(trimmed)
	case leadsWith("fn") || pubFn:
		nameIdx := 1
		if pubFn {
			nameIdx = 2
		}
		if len(idents) <= nameIdx {
			return replEntry{}, fmt.Errorf("fn needs a name: fn name(args) => expr, or fn name(args) { ... }")
		}
		if idents[nameIdx] == "main" {
			return replEntry{}, fmt.Errorf("the REPL generates fn main from your statements; define other functions and call them")
		}
		name := idents[nameIdx]
		// A chunk holding several fn definitions is append-only:
		// replacing one of them by name would need a real parser.
		fnCount := 0
		for _, id := range idents {
			if id == "fn" {
				fnCount++
			}
		}
		if fnCount > 1 {
			name = ""
		}
		return replEntry{kind: replFn, name: name, src: strings.TrimRight(chunk, " \t\r\n") + "\n"}, nil
	default:
		for _, id := range idents {
			if id == "return" || id == "exit_code" {
				return replEntry{}, fmt.Errorf("%s in a statement would end every later replay of the session; put it in a fn, or use :quit to leave", id)
			}
		}
		if isReplStatementForm(trimmed) {
			return replEntry{kind: replStmt, src: strings.TrimRight(chunk, " \t\r\n") + "\n"}, nil
		}
		// Bare expression: echo via print. The closing paren goes on
		// its own line so a trailing # comment cannot eat it.
		return replEntry{
			kind:       replStmt,
			src:        "print(\n" + strings.TrimRight(chunk, " \t\r\n") + "\n)\n",
			lineOffset: 1,
		}, nil
	}
}

func classifyReplImport(trimmed string) (replEntry, error) {
	rest := strings.TrimSpace(strings.TrimPrefix(trimmed, "import"))
	if !strings.HasPrefix(rest, "\"") {
		return replEntry{}, fmt.Errorf("import needs a quoted path: import \"lib.grass\"")
	}
	end := -1
	for i := 1; i < len(rest); i++ {
		if rest[i] == '\\' {
			return replEntry{}, fmt.Errorf("import paths with escapes are not supported in the REPL; use a plain path")
		}
		if rest[i] == '"' {
			end = i
			break
		}
		if rest[i] == '\n' {
			break
		}
	}
	if end < 0 {
		return replEntry{}, fmt.Errorf("unterminated import path")
	}
	path := rest[1:end]
	// Optional namespace alias (v3.24): `as lib`, then an
	// optional ';' and/or comment. The alias is validated
	// as a plain identifier here because it is written
	// into the generated session source; the compiler
	// still owns every other alias rule (collisions,
	// unknown members) and reports them as diagnostics.
	alias := ""
	tail := strings.TrimSpace(rest[end+1:])
	if i := strings.Index(tail, "#"); i >= 0 {
		tail = strings.TrimSpace(tail[:i])
	}
	tail = strings.TrimSpace(strings.TrimSuffix(tail, ";"))
	if tail != "" {
		fields := strings.Fields(tail)
		if len(fields) != 2 || fields[0] != "as" || !isReplAlias(fields[1]) {
			return replEntry{}, fmt.Errorf("one import per chunk: import \"lib.grass\", or import \"lib.grass\" as lib (got extra %q after the path)", tail)
		}
		alias = fields[1]
	}
	if !strings.HasSuffix(path, ".grass") {
		return replEntry{}, fmt.Errorf("import %q: pinned-package imports are not supported in the REPL (the session compiles in a temp dir, away from grass.lock); import a .grass file by path, or use grass run", path)
	}
	abs := path
	if !filepath.IsAbs(abs) {
		cwd, err := os.Getwd()
		if err != nil {
			return replEntry{}, err
		}
		abs = filepath.Join(cwd, path)
	}
	escaped := strings.ReplaceAll(strings.ReplaceAll(abs, "\\", "\\\\"), "\"", "\\\"")
	// The dedupe key is path+alias: the same file flat
	// and namespaced (or under two aliases) are distinct
	// session imports, while repeating the exact form is
	// the established no-op.
	name, src := abs, "import \""+escaped+"\"\n"
	if alias != "" {
		name = abs + "\x00" + alias
		src = "import \"" + escaped + "\" as " + alias + "\n"
	}
	return replEntry{
		kind: replImport,
		name: name,
		src:  src,
	}, nil
}

// isReplAlias reports whether s is a plain identifier
// usable as a module alias (v3.24). `as` itself is
// refused, matching the compiler; keywords pass here
// and are refused by the compiler with its diagnostic.
func isReplAlias(s string) bool {
	if s == "" || s == "as" {
		return false
	}
	for i := 0; i < len(s); i++ {
		c := s[i]
		if c == '_' || ('a' <= c && c <= 'z') || ('A' <= c && c <= 'Z') ||
			(i > 0 && '0' <= c && c <= '9') {
			continue
		}
		return false
	}
	return true
}

// isReplStatementForm reports whether a chunk is already a Grass
// statement (declaration, assignment, index assignment, if/while/
// for, break/continue, print) rather than a bare expression to echo.
// A bare if-expression is treated as an if statement and not echoed;
// assign it or print(...) it explicitly to see the value.
func isReplStatementForm(trimmed string) bool {
	idents := replIdents(stripReplStringsComments(trimmed))
	if len(idents) == 0 || !strings.HasPrefix(trimmed, idents[0]) {
		return false
	}
	switch idents[0] {
	case "let", "if", "while", "for", "print", "break", "continue":
		rest := trimmed[len(idents[0]):]
		return rest == "" || !isReplIdentChar(rest[0])
	}
	// ident (:= | =) ... or ident [ ... ] = ...
	rest := strings.TrimSpace(trimmed[len(idents[0]):])
	if strings.HasPrefix(rest, ":=") {
		return true
	}
	if strings.HasPrefix(rest, "=") && !strings.HasPrefix(rest, "==") {
		return true
	}
	if strings.HasPrefix(rest, "[") {
		stripped := stripReplStringsComments(rest)
		depth := 0
		for i := 0; i < len(stripped); i++ {
			switch stripped[i] {
			case '[':
				depth++
			case ']':
				depth--
				if depth == 0 {
					tail := strings.TrimSpace(rest[i+1:])
					return strings.HasPrefix(tail, "=") && !strings.HasPrefix(tail, "==")
				}
			}
		}
	}
	return false
}

// ---- input loop ----

// readReplLine reads one line bounded at replMaxLineBytes. An
// overlong line is discarded through its newline (or EOF) and
// reported, never truncated into a different program. eof reports
// that the stream ended with (or right after) this line.
func readReplLine(r *bufio.Reader) (line string, tooLong bool, eof bool) {
	var buf []byte
	for {
		frag, err := r.ReadSlice('\n')
		if !tooLong {
			buf = append(buf, frag...)
			if len(buf) > replMaxLineBytes+2 { // +2: \r\n
				tooLong = true
				buf = nil
			}
		}
		switch err {
		case nil:
			line = strings.TrimRight(string(buf), "\r\n")
			if len(line) > replMaxLineBytes {
				tooLong = true
			}
			return line, tooLong, false
		case bufio.ErrBufferFull:
			continue
		default: // io.EOF or a read error: either way input is over
			line = strings.TrimRight(string(buf), "\r\n")
			if len(line) > replMaxLineBytes {
				tooLong = true
			}
			return line, tooLong, true
		}
	}
}

// runRepl is the REPL loop. Prompts and the banner go to errOut and
// only when interactive (stdin is a terminal), so piped input
// produces exactly the program output on stdout. Exit code: 1 if
// any chunk failed during the session, else 0.
func runRepl(in io.Reader, out, errOut io.Writer, interactive bool, runner replRunFunc) int {
	s := &replSession{out: out, errOut: errOut, runner: runner}
	if interactive {
		fmt.Fprintf(errOut, "grass repl (v%s) — :help for commands, :quit to exit\n", version)
		fmt.Fprint(errOut, "Statements replay the session: earlier side effects repeat (see :help).\n")
	}
	reader := bufio.NewReaderSize(in, 4096)
	var pending []string
	pendingBytes := 0
	// After an over-cap chunk is discarded, its remaining lines are
	// still that chunk, not new input: keep discarding until the
	// bracket balance says the chunk would have ended.
	discardBalance := 0
	discarding := false
	for {
		if interactive {
			if len(pending) == 0 {
				fmt.Fprint(errOut, "grass> ")
			} else {
				fmt.Fprint(errOut, "...> ")
			}
		}
		line, tooLong, eof := readReplLine(reader)
		if discarding && !tooLong {
			discardBalance += replBalance(line)
			if discardBalance <= 0 {
				discarding = false
			}
		} else if tooLong {
			fmt.Fprintf(errOut, "grass repl: line over %d bytes discarded; chunk not added\n", replMaxLineBytes)
			s.failed = true
			pending, pendingBytes = nil, 0
		} else if len(pending) == 0 && isReplCommandLine(line) {
			if handleReplCommand(s, strings.TrimSpace(line)) {
				return replExitCode(s)
			}
		} else if len(pending) == 0 && strings.TrimSpace(line) == "" {
			// Blank line between chunks: nothing to submit.
		} else if !(line == "" && eof) {
			// Chunk bytes are the joined chunk's bytes:
			// newlines BETWEEN lines count, a trailing
			// newline does not (v3.25.1 LOW: counting it
			// discarded a line of exactly the 64 KiB cap,
			// which is inside both stated bounds).
			if len(pending) > 0 {
				pendingBytes++
			}
			pending = append(pending, line)
			pendingBytes += len(line)
			if pendingBytes > replMaxChunkBytes {
				fmt.Fprintf(errOut, "grass repl: chunk over %d bytes discarded; not added\n", replMaxChunkBytes)
				s.failed = true
				discardBalance = replBalance(strings.Join(pending, "\n"))
				discarding = discardBalance > 0
				pending, pendingBytes = nil, 0
			} else if replBalance(strings.Join(pending, "\n")) <= 0 {
				chunk := strings.Join(pending, "\n")
				pending, pendingBytes = nil, 0
				if strings.TrimSpace(meaningfulReplText(chunk)) != "" {
					s.submit(chunk)
				}
			}
		}
		if eof {
			if len(pending) > 0 {
				fmt.Fprint(errOut, "grass repl: incomplete input at EOF discarded (unbalanced braces?)\n")
				s.failed = true
			}
			return replExitCode(s)
		}
	}
}

func replExitCode(s *replSession) int {
	if s.failed {
		return 1
	}
	return 0
}

func isReplCommandLine(line string) bool {
	return strings.HasPrefix(strings.TrimSpace(line), ":")
}

// handleReplCommand runs one :command; it reports whether to quit.
func handleReplCommand(s *replSession, cmd string) bool {
	switch cmd {
	case ":help":
		io.WriteString(s.out, replHelp)
	case ":quit", ":exit":
		return true
	case ":clear":
		s.imports, s.fns, s.stmts = nil, nil, nil
	case ":show":
		io.WriteString(s.out, s.show())
	default:
		fmt.Fprintf(s.errOut, "grass repl: unknown command %q (:help lists commands)\n", cmd)
		s.failed = true
	}
	return false
}

// ---- compile + run through the existing grassc pipeline ----

// markerWriter discards everything up to and including marker+"\n"
// (the replay of earlier statements), then retains up to cap bytes.
// It keeps a short pre-marker tail so a replay that dies before the
// marker can still show why. Writes never block the child: excess
// is counted as truncation and dropped.
type markerWriter struct {
	marker  []byte
	found   bool
	pending []byte // possible partial marker at the end of a write
	tail    []byte // last bytes before the marker
	buf     bytes.Buffer
	cap     int
	trunc   bool
}

const replTailBytes = 4096

func newMarkerWriter(marker string, cap int) *markerWriter {
	return &markerWriter{marker: []byte(marker + "\n"), cap: cap}
}

func (w *markerWriter) Write(p []byte) (int, error) {
	n := len(p)
	if w.found {
		w.retain(p)
		return n, nil
	}
	data := append(append([]byte(nil), w.pending...), p...)
	if i := bytes.Index(data, w.marker); i >= 0 {
		w.keepTail(data[:i])
		w.found = true
		w.pending = nil
		w.retain(data[i+len(w.marker):])
		return n, nil
	}
	// No marker yet: everything except a possible partial marker at
	// the end is replay output. Keep only the diagnostic tail.
	keep := len(w.marker) - 1
	if keep > len(data) {
		keep = len(data)
	}
	w.keepTail(data[:len(data)-keep])
	w.pending = append([]byte(nil), data[len(data)-keep:]...)
	return n, nil
}

func (w *markerWriter) keepTail(p []byte) {
	w.tail = append(w.tail, p...)
	if len(w.tail) > replTailBytes {
		w.tail = append([]byte(nil), w.tail[len(w.tail)-replTailBytes:]...)
	}
}

func (w *markerWriter) retain(p []byte) {
	if room := w.cap - w.buf.Len(); room > 0 {
		if len(p) > room {
			w.buf.Write(p[:room])
			w.trunc = true
		} else {
			w.buf.Write(p)
		}
	} else if len(p) > 0 {
		w.trunc = true
	}
}

// cappedBuffer retains at most cap bytes and drops the rest.
type cappedBuffer struct {
	buf bytes.Buffer
	cap int
}

func (c *cappedBuffer) Write(p []byte) (int, error) {
	if room := c.cap - c.buf.Len(); room > 0 {
		if len(p) > room {
			c.buf.Write(p[:room])
		} else {
			c.buf.Write(p)
		}
	}
	return len(p), nil
}

// replCommandContext bounds one phase by timeout and by Ctrl-C.
// The signal handler exists only for the phase: at the prompt,
// Ctrl-C keeps its default meaning and exits the REPL.
func replCommandContext(timeout time.Duration) (context.Context, context.CancelFunc) {
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	ctx, stop := signal.NotifyContext(ctx, os.Interrupt)
	return ctx, func() {
		stop()
		cancel()
	}
}

func replPhaseError(ctx context.Context, err error) (timedOut, interrupted bool) {
	if ctx.Err() == context.DeadlineExceeded {
		return true, false
	}
	if ctx.Err() == context.Canceled {
		return false, true
	}
	if exitErr, ok := err.(*exec.ExitError); ok {
		if status, ok := exitErr.ProcessState.Sys().(syscall.WaitStatus); ok &&
			status.Signaled() && status.Signal() == syscall.SIGINT {
			return false, true
		}
	}
	return false, false
}

// makeReplRunner is the real runner: write the generated session
// into the session temp dir, compile it with grassc exactly like
// `grass run` does, and run the binary with empty stdin (stdin
// belongs to the REPL; read_stdin sees EOF) in the user's cwd, so
// file builtins resolve where the user is standing. grass.policy
// is not consulted: it is inert since v2.0.0.
func makeReplRunner(grassc, dir string, compileTimeout, runTimeout time.Duration) replRunFunc {
	srcPath := filepath.Join(dir, "session.grass")
	binPath := filepath.Join(dir, "program")
	return func(src string, execute bool, marker string) replResult {
		if err := os.WriteFile(srcPath, []byte(src), 0o644); err != nil {
			return replResult{err: fmt.Errorf("write session source: %v", err), compilePhase: true}
		}
		ctx, cancel := replCommandContext(compileTimeout)
		cmd := exec.CommandContext(ctx, grassc, "compile", srcPath, "-o", binPath,
			"--diagnostics-json", "--mode", "auto")
		setProcessGroupKill(cmd)
		stdout := &cappedBuffer{cap: replMaxOutputBytes}
		stderr := &cappedBuffer{cap: 64 * 1024}
		cmd.Stdout = stdout
		cmd.Stderr = stderr
		err := runGroupCommand(cmd)
		timedOut, interrupted := replPhaseError(ctx, err)
		cancel()
		if timedOut || interrupted {
			return replResult{err: err, timedOut: timedOut, interrupted: interrupted, compilePhase: true}
		}
		if err != nil {
			var doc diagnosticsDoc
			if jerr := json.Unmarshal(stdout.buf.Bytes(), &doc); jerr == nil && len(doc.Diagnostics) > 0 {
				return replResult{diags: doc.Diagnostics, compilePhase: true}
			}
			msg := strings.TrimSpace(stdout.buf.String() + "\n" + stderr.buf.String())
			if msg == "" {
				msg = fmt.Sprintf("grassc failed with no message (exit: %v)", err)
			}
			return replResult{diags: []diagnostic{{File: srcPath, Message: msg}}, compilePhase: true}
		}
		if !execute {
			return replResult{markerFound: true}
		}
		ctx, cancel = replCommandContext(runTimeout)
		defer cancel()
		run := exec.CommandContext(ctx, binPath)
		setProcessGroupKill(run)
		run.Stdin = strings.NewReader("")
		outW := newMarkerWriter(marker, replMaxOutputBytes)
		errW := newMarkerWriter(marker, replMaxOutputBytes)
		run.Stdout = outW
		run.Stderr = errW
		err = runGroupCommand(run)
		timedOut, interrupted = replPhaseError(ctx, err)
		// Runtime messages name the generated file by its temp
		// path; show the session name instead (:show prints it).
		scrub := func(s string) string {
			return strings.ReplaceAll(s, srcPath, "session.grass")
		}
		res := replResult{
			stdout:      scrub(outW.buf.String()),
			stderr:      scrub(errW.buf.String()),
			stdoutTail:  scrub(string(outW.tail)),
			stderrTail:  scrub(string(errW.tail)),
			markerFound: outW.found,
			stdoutTrunc: outW.trunc,
			stderrTrunc: errW.trunc,
			timedOut:    timedOut,
			interrupted: interrupted,
		}
		if timedOut || interrupted {
			res.err = err
			return res
		}
		if err != nil {
			if exitErr, ok := err.(*exec.ExitError); ok {
				if code := exitErr.ExitCode(); code >= 0 {
					res.exitCode = code
				} else if status, ok := exitErr.ProcessState.Sys().(syscall.WaitStatus); ok && status.Signaled() {
					res.exitCode = 128 + int(status.Signal())
				} else {
					res.exitCode = 1
				}
			} else {
				res.err = fmt.Errorf("could not run the compiled session: %v", err)
			}
		}
		return res
	}
}

// cmdRepl returns the process exit code; deferred temp-dir cleanup
// runs because main is the only os.Exit caller (audit F1 shape).
func cmdRepl(args []string) int {
	if len(args) > 0 {
		fmt.Fprint(os.Stderr, "usage: grass repl\n")
		return 2
	}
	grassc, err := findGrassc()
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass repl: %v\n", err)
		return 1
	}
	dir, err := os.MkdirTemp("", "grass-repl-*")
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass repl: could not create temp dir: %v\n", err)
		return 1
	}
	defer os.RemoveAll(dir)
	runner := makeReplRunner(grassc, dir, replCompileTimeout, replRunTimeout)
	return runRepl(os.Stdin, os.Stdout, os.Stderr, isTTY(os.Stdin), runner)
}
