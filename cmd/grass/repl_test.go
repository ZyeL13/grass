// Tests for the REPL (v3.21). Integration tests drive the real
// binary with piped stdin (the non-TTY path: no banner, no
// prompts, program output only); unit tests cover classification,
// balance, bounds, and the marker writer with a fake runner.

package main

import (
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
	"testing"
	"time"
)

// runGrassRepl runs `grass repl` in dir with input on stdin.
func runGrassRepl(t *testing.T, bin, dir string, extraEnv []string, input string) (int, string, string) {
	t.Helper()
	cmd := exec.Command(bin, "repl")
	cmd.Dir = dir
	cmd.Env = append(os.Environ(), extraEnv...)
	cmd.Stdin = strings.NewReader(input)
	var stdout, stderr strings.Builder
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	code := 0
	if err != nil {
		if exitErr, ok := err.(*exec.ExitError); ok {
			code = exitErr.ExitCode()
		} else {
			t.Fatalf("run grass repl: %v", err)
		}
	}
	return code, stdout.String(), stderr.String()
}

// TestReplPipedSessionEchoAndState: fn definitions and statements
// accumulate, bare expressions echo, earlier output is not replayed
// into stdout, :show prints the generated program, :quit stops
// input, and piped mode has no banner or prompts.
func TestReplPipedSessionEchoAndState(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	input := "fn square(x) => x * x\n" +
		"x := 7\n" +
		"square(x)\n" +
		"print(\"x is\")\n" +
		"x + 1\n" +
		":show\n" +
		":quit\n" +
		"print(\"never\")\n"
	code, stdout, stderr := runGrassRepl(t, grass, work,
		[]string{"GRASS_GRASSC=" + grassc}, input)
	if code != 0 || stderr != "" {
		t.Fatalf("code=%d stderr=%q stdout=%q", code, stderr, stdout)
	}
	if !strings.HasPrefix(stdout, "49\nx is\n8\n") {
		t.Fatalf("stdout=%q, want echo/state output first", stdout)
	}
	if strings.Count(stdout, "\nx is\n") != 1 {
		t.Fatalf("earlier print replayed into stdout:\n%s", stdout)
	}
	if strings.Contains(stdout, "grass>") || strings.Contains(stdout, "never") {
		t.Fatalf("prompt or post-:quit input leaked:\n%s", stdout)
	}
	for _, want := range []string{
		"fn square(x) => x * x\n", "fn main() {\n", "x := 7\n",
		"print(\nsquare(x)\n)\n",
	} {
		if !strings.Contains(stdout, want) {
			t.Fatalf(":show missing %q:\n%s", want, stdout)
		}
	}
	// Extra arguments are a usage error, like other commands.
	code, _, stderr = runGrass(t, grass, nil, "repl", "extra")
	if code != 2 || !strings.Contains(stderr, "usage: grass repl") {
		t.Fatalf("repl extra: code=%d stderr=%q", code, stderr)
	}
}

// TestReplFailedChunkDoesNotPoison: compile errors, redeclaration,
// and refused return/exit_code leave the session exactly as it was;
// later chunks still see earlier state. Any failure makes the
// process exit 1.
func TestReplFailedChunkDoesNotPoison(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	input := "x := 10\n" +
		"print(x)\n" +
		"y := missing + 1\n" +
		"x + 5\n" +
		"x := 11\n" +
		"x = 11\n" +
		"x\n" +
		"exit_code(0)\n" +
		"return 1\n" +
		"x * 2\n"
	code, stdout, stderr := runGrassRepl(t, grass, work,
		[]string{"GRASS_GRASSC=" + grassc}, input)
	if code != 1 {
		t.Fatalf("code=%d, want 1 after failed chunks; stdout=%q stderr=%q", code, stdout, stderr)
	}
	if stdout != "10\n15\n11\n22\n" {
		t.Fatalf("stdout=%q, want state preserved across failures", stdout)
	}
	for _, want := range []string{"repl:1:", "already declared", "exit_code", "return"} {
		if !strings.Contains(stderr, want) {
			t.Fatalf("stderr missing %q:\n%s", want, stderr)
		}
	}
}

// TestReplMultilineAndCommands: brace-balance continuation for fn
// and if blocks (} else { on one line), :help states the replay
// cost, unknown commands fail, :clear really forgets, :exit leaves.
func TestReplMultilineAndCommands(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	input := "fn classify(n) {\n" +
		"    if n > 0 {\n" +
		"        return \"pos\"\n" +
		"    } else {\n" +
		"        return \"neg\"\n" +
		"    }\n" +
		"}\n" +
		"classify(3)\n" +
		"if true {\n" +
		"    print(\"block\")\n" +
		"} else {\n" +
		"    print(\"no\")\n" +
		"}\n" +
		":help\n" +
		":bogus\n" +
		":clear\n" +
		"classify(3)\n" +
		":exit\n"
	code, stdout, stderr := runGrassRepl(t, grass, work,
		[]string{"GRASS_GRASSC=" + grassc}, input)
	if code != 1 {
		t.Fatalf("code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
	if !strings.HasPrefix(stdout, "pos\nblock\n") {
		t.Fatalf("stdout=%q, want multiline results first", stdout)
	}
	for _, want := range []string{":clear", "RE-RUNS", "side effects"} {
		if !strings.Contains(stdout, want) {
			t.Fatalf(":help missing %q:\n%s", want, stdout)
		}
	}
	if !strings.Contains(stderr, "unknown command \":bogus\"") {
		t.Fatalf("stderr=%q, want unknown command", stderr)
	}
	if strings.Count(stdout, "pos\n") != 1 {
		t.Fatalf(":clear did not forget classify:\n%s", stdout)
	}
}

// TestReplClassificationAndBalance: the lexical scan decides chunk
// placement and echo wrapping; strings/comments never trigger
// keywords or brackets; the marker writer separates replay output
// even when the marker straddles writes, and truncates bounded.
func TestReplClassificationAndBalance(t *testing.T) {
	cases := []struct {
		chunk   string
		kind    replKind
		name    string
		wantSrc string
		wantErr string
	}{
		{"1 + 2", replStmt, "", "print(\n1 + 2\n)\n", ""},
		{"x == 1", replStmt, "", "print(\nx == 1\n)\n", ""},
		{"x := 1", replStmt, "", "x := 1\n", ""},
		{"let mut y = 2", replStmt, "", "let mut y = 2\n", ""},
		{"a[0] = 9", replStmt, "", "a[0] = 9\n", ""},
		{"m[\"k\"] = 9", replStmt, "", "m[\"k\"] = 9\n", ""},
		{"print(\"exit_code return\")", replStmt, "", "print(\"exit_code return\")\n", ""},
		{"x := 1 # return exit_code", replStmt, "", "x := 1 # return exit_code\n", ""},
		{"fn f(x) => x", replFn, "f", "fn f(x) => x\n", ""},
		{"fn main() { print(1) }", replFn, "", "", "generates fn main"},
		{"if true { return 1 }", replStmt, "", "", "return in a statement"},
		{"exit_code(0)", replStmt, "", "", "exit_code in a statement"},
		{"import \"math\"", replImport, "", "", "pinned-package imports are not supported"},
		{"import \"lib.txt\"", replImport, "", "", "pinned-package imports are not supported"},
	}
	for _, c := range cases {
		entry, err := classifyReplChunk(c.chunk)
		if c.wantErr != "" {
			if err == nil || !strings.Contains(err.Error(), c.wantErr) {
				t.Errorf("classify %q: err=%v, want %q", c.chunk, err, c.wantErr)
			}
			continue
		}
		if err != nil || entry.kind != c.kind || entry.name != c.name || entry.src != c.wantSrc {
			t.Errorf("classify %q: entry=%+v err=%v", c.chunk, entry, err)
		}
	}
	// File imports absolutize against the cwd.
	entry, err := classifyReplChunk("import \"lib.grass\"")
	if err != nil || entry.kind != replImport || !filepath.IsAbs(entry.name) ||
		!strings.HasSuffix(entry.name, "lib.grass") {
		t.Fatalf("import classify: %+v err=%v", entry, err)
	}
	balances := map[string]int{
		"fn f(x) {":         1,
		"print(\"{\") # }":  0,
		"a := [1,\n2":       1,
		"}":                 -1,
		"m := {\"k\": [1]}": 0,
	}
	for src, want := range balances {
		if got := replBalance(src); got != want {
			t.Errorf("balance %q = %d, want %d", src, got, want)
		}
	}
	// Marker split across writes; replay kept only as tail.
	w := newMarkerWriter("__m__", 4)
	w.Write([]byte("old output\n__m"))
	w.Write([]byte("__\nnew output here"))
	if !w.found || w.buf.String() != "new " || !w.trunc {
		t.Fatalf("marker writer: found=%v buf=%q trunc=%v", w.found, w.buf.String(), w.trunc)
	}
	if !strings.Contains(string(w.tail), "old output") {
		t.Fatalf("marker tail=%q", w.tail)
	}
}

// TestReplBoundsAndTimeout: overlong lines and chunks are discarded
// whole and the session continues; incomplete input at EOF fails;
// session byte/chunk caps refuse without committing; a timed-out
// chunk is not committed.
func TestReplBoundsAndTimeout(t *testing.T) {
	okRunner := func(src string, execute bool, marker string) replResult {
		return replResult{stdout: "ok\n", markerFound: true}
	}
	var out, errOut strings.Builder
	input := strings.Repeat("1", replMaxLineBytes+10) + "\n1 + 1\n"
	if code := runRepl(strings.NewReader(input), &out, &errOut, false, okRunner); code != 1 ||
		out.String() != "ok\n" || !strings.Contains(errOut.String(), "line over") {
		t.Fatalf("long line: code=%d out=%q err=%q", code, out.String(), errOut.String())
	}
	// A line of exactly replMaxLineBytes is inside both
	// bounds (line and chunk) and must be submitted, not
	// discarded by newline accounting (v3.25.1 LOW).
	out.Reset()
	errOut.Reset()
	exact := "#" + strings.Repeat("x", replMaxLineBytes-1) + "\n"
	// The exact-size line is a comment (not submitted);
	// a bare expression of exactly the cap after it must
	// reach the runner, proving neither was discarded.
	exactExpr := "1" + strings.Repeat(" ", replMaxLineBytes-1) + "\n"
	if code := runRepl(strings.NewReader(exact+exactExpr), &out, &errOut, false, okRunner); code != 0 ||
		out.String() != "ok\n" {
		t.Fatalf("exact-cap line: code=%d out=%q err=%q", code, out.String(), errOut.String())
	}
	out.Reset()
	errOut.Reset()
	bigChunk := "fn f() {\n" + strings.Repeat("# "+strings.Repeat("x", 60)+"\n", 2000) + "}\n1 + 1\n"
	if code := runRepl(strings.NewReader(bigChunk), &out, &errOut, false, okRunner); code != 1 ||
		out.String() != "ok\n" || !strings.Contains(errOut.String(), "chunk over") {
		t.Fatalf("big chunk: code=%d out=%q err=%q", code, out.String(), errOut.String())
	}
	out.Reset()
	errOut.Reset()
	if code := runRepl(strings.NewReader("if true {\n"), &out, &errOut, false, okRunner); code != 1 ||
		!strings.Contains(errOut.String(), "incomplete input at EOF") {
		t.Fatalf("incomplete EOF: code=%d err=%q", code, errOut.String())
	}
	// Session caps and timeout, directly on the session.
	var sOut, sErr strings.Builder
	s := &replSession{out: &sOut, errOut: &sErr, runner: okRunner}
	s.stmts = []replEntry{{kind: replStmt, src: strings.Repeat("x", replMaxSessionBytes) + "\n"}}
	s.submit("1 + 1")
	if len(s.stmts) != 1 || !s.failed || !strings.Contains(sErr.String(), "session would be") {
		t.Fatalf("session byte cap: stmts=%d err=%q", len(s.stmts), sErr.String())
	}
	s = &replSession{out: &sOut, errOut: &sErr, runner: okRunner}
	for i := 0; i < replMaxChunks; i++ {
		s.stmts = append(s.stmts, replEntry{kind: replStmt, src: "print(1)\n"})
	}
	s.submit("1 + 1")
	if len(s.stmts) != replMaxChunks || !strings.Contains(sErr.String(), "chunk limit") {
		t.Fatalf("session chunk cap: stmts=%d err=%q", len(s.stmts), sErr.String())
	}
	timeoutRunner := func(src string, execute bool, marker string) replResult {
		return replResult{err: errors.New("deadline"), timedOut: true, markerFound: true}
	}
	s = &replSession{out: &sOut, errOut: &sErr, runner: timeoutRunner}
	s.submit("sleep_ms(999999)")
	if len(s.stmts) != 0 || !s.failed {
		t.Fatalf("timeout committed: stmts=%d failed=%v", len(s.stmts), s.failed)
	}
}

// TestReplImportAndRedefine: a relative file import resolves
// against the cwd, re-importing is a no-op, redefining a session
// fn replaces it, and a pinned-package import is refused by name.
func TestReplImportAndRedefine(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	writeFile(t, work, "lib.grass", "# library\nfn triple(x) => x * 3\n")
	input := "import \"lib.grass\"\n" +
		"import \"lib.grass\"\n" +
		"triple(4)\n" +
		"fn double(x) => x * 2\n" +
		"double(4)\n" +
		"fn double(x) => x * 10\n" +
		"double(4)\n" +
		"import \"math\"\n"
	code, stdout, stderr := runGrassRepl(t, grass, work,
		[]string{"GRASS_GRASSC=" + grassc}, input)
	if code != 1 || stdout != "12\n8\n40\n" {
		t.Fatalf("code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
	if !strings.Contains(stderr, "pinned-package imports are not supported") {
		t.Fatalf("stderr=%q", stderr)
	}
}

// TestReplNamespacedImport (v3.24): `import "lib.grass" as
// lib` binds a namespace in the session, repeating the exact
// form is a no-op, the same file can also be flat-imported,
// and a malformed alias is refused by name before anything
// reaches the generated session source.
func TestReplNamespacedImport(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	writeFile(t, work, "lib.grass", "# library\nfn double(x) => x * 2\n")
	input := "import \"lib.grass\" as lib\n" +
		"lib.double(21)\n" +
		"import \"lib.grass\" as lib\n" +
		"import \"lib.grass\"\n" +
		"double(21)\n" +
		"import \"lib.grass\" as 9x\n"
	code, stdout, stderr := runGrassRepl(t, grass, work,
		[]string{"GRASS_GRASSC=" + grassc}, input)
	if code != 1 || stdout != "42\n42\n" {
		t.Fatalf("code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
	if !strings.Contains(stderr, "one import per chunk") {
		t.Fatalf("stderr=%q", stderr)
	}
	// Classification: alias forms carry distinct dedupe
	// keys, and injection-shaped tails never classify.
	flat, err := classifyReplChunk("import \"lib.grass\"")
	if err != nil {
		t.Fatalf("flat classify: %v", err)
	}
	aliased, err := classifyReplChunk("import \"lib.grass\" as lib # note")
	if err != nil || aliased.name == flat.name ||
		!strings.HasSuffix(aliased.src, " as lib\n") {
		t.Fatalf("aliased classify: %+v err=%v", aliased, err)
	}
	for _, bad := range []string{
		"import \"lib.grass\" as",
		"import \"lib.grass\" as as",
		"import \"lib.grass\" as lib extra",
		"import \"lib.grass\" lib",
	} {
		if _, err := classifyReplChunk(bad); err == nil {
			t.Errorf("classify %q: want error", bad)
		}
	}
}

// TestReplTimeoutKillsExecChild (v3.25.1 MEDIUM): a chunk
// blocked in exec() times out and the exec child dies with
// the session program, not orphaned to init. The runner used
// CommandContext's default kill (the direct child only) and
// the exec runtime put its child in its own process group.
func TestReplTimeoutKillsExecChild(t *testing.T) {
	work := t.TempDir()
	grassc := findGrasscForTest(t)
	pidPath := filepath.Join(work, "repl-exec-child.pid")
	runner := makeReplRunner(grassc, work, 60*time.Second, 3*time.Second)
	src := "fn main() {\n" +
		"    print(\"__m__\")\n" +
		"    r := exec(\"sh\", [\"-c\", \"echo $$ > " + pidPath + "; sleep 30\"])\n" +
		"    print(\"exec-done\")\n}\n"
	res := runner(src, true, "__m__")
	if !res.timedOut {
		t.Fatalf("runner result = %+v, want timeout", res)
	}
	child := waitPidFile(t, pidPath)
	t.Cleanup(func() { _ = syscall.Kill(child, syscall.SIGKILL) })
	waitPidDead(t, child, "exec child survived REPL timeout")
}
