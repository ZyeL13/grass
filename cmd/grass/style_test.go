package main

// Terminal style invariants (v3.14, tree + sprout spec):
// piped output byte-identical plain unless --pretty,
// exit codes unchanged, --quiet keeps failures only,
// styling never writes stderr, sprout alignment literal.

import (
	"strings"
	"testing"
)

func TestStyleRenderTree(t *testing.T) {
	saved := style
	defer func() { style = saved }()
	entries := []treeEntry{
		{label: "a_test.grass", ok: true, suffix: "0.12s"},
		{label: "b_test.grass", details: []string{
			"assertion failed at b_test.grass:2",
			"assert(total == 42)",
		}},
	}
	style = styleOpts{pretty: true}
	got := renderTree("grass test", entries, "1/2 passed · 1 failed")
	for _, want := range []string{
		"  \\ | /\n",
		" -- 🌱 --  grass " + version + "\n",
		"  / | \\   growing something reliable\n\n",
		"grass test\n",
		"├─ a_test.grass ✓ 0.12s\n",
		"└─ b_test.grass ✗\n",
		"   └─ assertion failed at b_test.grass:2\n",
		"      assert(total == 42)\n",
		"\n1/2 passed · 1 failed\n",
	} {
		if !strings.Contains(got, want) {
			t.Fatalf("styled tree lacks %q:\n%s", want, got)
		}
	}
	if strings.Contains(got, "\x1b[") {
		t.Fatalf("piped styled output must carry no ANSI:\n%q", got)
	}
	// Quiet: header and summary suppressed, failures kept,
	// passing entries dropped; all-pass renders nothing.
	style = styleOpts{pretty: true, quiet: true}
	got = renderTree("grass test", entries, "1/2 passed · 1 failed")
	if strings.Contains(got, "🌱") || strings.Contains(got, "passed") ||
		strings.Contains(got, "a_test.grass") ||
		!strings.Contains(got, "└─ b_test.grass ✗") {
		t.Fatalf("quiet tree wrong:\n%s", got)
	}
	if got := renderTree("grass test", entries[:1], "1/1 passed"); got != "" {
		t.Fatalf("quiet all-pass must render nothing, got %q", got)
	}
	// Color policy: NO_COLOR and TERM=dumb win, pipe wins.
	lookup := func(env map[string]string) func(string) (string, bool) {
		return func(k string) (string, bool) { v, ok := env[k]; return v, ok }
	}
	if colorEnabled(true, lookup(map[string]string{"NO_COLOR": ""})) {
		t.Fatal("NO_COLOR must disable color")
	}
	if colorEnabled(true, lookup(map[string]string{"TERM": "dumb"})) {
		t.Fatal("TERM=dumb must disable color")
	}
	if colorEnabled(false, lookup(nil)) {
		t.Fatal("pipe must disable color")
	}
	if !colorEnabled(true, lookup(map[string]string{"TERM": "xterm"})) {
		t.Fatal("tty must enable color")
	}
}

func TestStylePrettyQuietIntegration(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	writeFile(t, dir, "a_test.grass",
		"fn main() {\n    print(assert(1 == 1, \"one\"))\n}\n")
	writeFile(t, dir, "b_test.grass",
		"fn main() {\n    print(assert(1 == 2, \"sum drifted\"))\n}\n")

	// Piped plain: byte-identical legacy shape, no sprout,
	// no tree glyphs, no ANSI.
	code, stdout, _ := runGrass(t, bin, env, "test", dir)
	if code != 1 || !strings.Contains(stdout, "PASS ") ||
		!strings.Contains(stdout, "FAIL ") ||
		!strings.Contains(stdout, "1/2 tests passed") ||
		strings.Contains(stdout, "🌱") ||
		strings.Contains(stdout, "├─") ||
		strings.Contains(stdout, "\x1b[") {
		t.Fatalf("piped plain code=%d stdout:\n%s", code, stdout)
	}
	// --pretty forces the styled form into the pipe, exit
	// code unchanged, still no ANSI.
	code, stdout, _ = runGrass(t, bin, env, "test", "--pretty", dir)
	if code != 1 || !strings.Contains(stdout, "🌱") ||
		!strings.Contains(stdout, "✓") ||
		!strings.Contains(stdout, "✗") ||
		!strings.Contains(stdout, "1/2 passed · 1 failed") ||
		strings.Contains(stdout, "\x1b[") {
		t.Fatalf("pretty code=%d stdout:\n%s", code, stdout)
	}
	// --quiet (global and per-command): failures kept,
	// header/summary/passes gone, exit unchanged.
	for _, args := range [][]string{
		{"--quiet", "test", "--pretty", dir},
		{"test", "--quiet", dir},
	} {
		code, stdout, _ = runGrass(t, bin, env, args...)
		if code != 1 || strings.Contains(stdout, "🌱") ||
			strings.Contains(stdout, "passed") ||
			strings.Contains(stdout, "a_test.grass ✓") ||
			strings.Contains(stdout, "PASS ") ||
			!strings.Contains(stdout, "b_test.grass") {
			t.Fatalf("quiet %v code=%d stdout:\n%s", args, code, stdout)
		}
	}

	// fmt --check: stderr byte-identical plain vs pretty
	// (errors keep their channel); tree goes to stdout.
	unformatted := writeFile(t, dir, "main.grass", "fn main() {\nprint(1)\n}\n")
	codePlain, outPlain, errPlain := runGrass(t, bin, env, "fmt", "--check", unformatted)
	codePretty, outPretty, errPretty := runGrass(t, bin, env, "fmt", "--check", "--pretty", unformatted)
	if codePlain != 1 || codePretty != 1 || outPlain != "" ||
		errPlain != errPretty ||
		!strings.Contains(outPretty, "✗ needs formatting") ||
		!strings.Contains(outPretty, "run: grass fmt "+unformatted) {
		t.Fatalf("fmt check plain=(%d,%q,%q) pretty=(%d,%q,%q)",
			codePlain, outPlain, errPlain, codePretty, outPretty, errPretty)
	}

	// lock/verify pretty shapes; plain lock line unchanged.
	writeFile(t, dir, "lib.grass", "fn double(x) => x * 2\n")
	app := writeFile(t, dir, "app.grass",
		"import \"lib.grass\"\nfn main() { print(double(2)) }\n")
	code, stdout, _ = runGrass(t, bin, env, "lock", "--pretty", app)
	if code != 0 || !strings.Contains(stdout, "✓ pinned") ||
		!strings.Contains(stdout, "grass.lock written · 2 files") {
		t.Fatalf("lock pretty code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, env, "verify", app)
	if code != 0 || !strings.Contains(stdout, "matches grass.lock (2 files)") ||
		strings.Contains(stdout, "🌱") {
		t.Fatalf("verify plain code=%d stdout:\n%s", code, stdout)
	}
	writeFile(t, dir, "lib.grass", "fn double(x) => x * 3\n")
	code, stdout, stderr := runGrass(t, bin, env, "verify", "--pretty", app)
	if code != 1 || !strings.Contains(stdout, "✗ changed") ||
		!strings.Contains(stdout, "verify failed · run: grass lock "+app) ||
		!strings.Contains(stderr, "changed lib.grass") {
		t.Fatalf("verify drift code=%d stdout:\n%s stderr:\n%s", code, stdout, stderr)
	}
}
