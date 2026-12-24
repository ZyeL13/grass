// Tests for the grass CLI.
//
// These are integration tests: they build the real `grass` binary and
// run it as a subprocess, because the bugs they guard (audit F1, F2)
// only show up across process boundaries — `os.Exit` skipping a
// `defer`, a compiler deleting the file it just built. A unit test
// that calls the functions in-process would not catch either one.
//
// Run with: go test ./...
// The tests that need the real compiler skip when `grassc` cannot be
// found (GRASS_GRASSC, ../../compiler/target/release/grassc, or PATH);
// build it first with `cargo build --release` in compiler/.

package main

import (
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

const helloSource = "fn main() {\n    print(\"Hello, Grass\")\n}\n"

const badQuoteSource = "fn main() {\n    print(\"Hello, Grass)\n}\n"

// buildGrass compiles the CLI in this package into dir and returns
// the path of the built binary.
func buildGrass(t *testing.T, dir string) string {
	t.Helper()
	out := filepath.Join(dir, "grass")
	cmd := exec.Command("go", "build", "-o", out, ".")
	cmd.Dir = "."
	if b, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("go build grass: %v\n%s", err, b)
	}
	return out
}

// findGrasscForTest locates the real compiler for the tests that need it.
// Skips the test when it cannot be found.
func findGrasscForTest(t *testing.T) string {
	t.Helper()
	if p := os.Getenv("GRASS_GRASSC"); p != "" {
		return p
	}
	for _, cand := range []string{
		"../../compiler/target/release/grassc",
		"./grassc",
	} {
		if abs, err := filepath.Abs(cand); err == nil {
			if _, err := os.Stat(abs); err == nil {
				return abs
			}
		}
	}
	if p, err := exec.LookPath("grassc"); err == nil {
		return p
	}
	t.Skip("grassc not found; run `cargo build --release` in compiler/ first")
	return ""
}

func writeFile(t *testing.T, dir, name, content string) string {
	t.Helper()
	p := filepath.Join(dir, name)
	if err := os.WriteFile(p, []byte(content), 0o644); err != nil {
		t.Fatalf("write %s: %v", p, err)
	}
	return p
}

// runGrass runs the built CLI with extra env vars and returns its
// exit code, stdout and stderr.
func runGrass(t *testing.T, bin string, extraEnv []string, args ...string) (int, string, string) {
	t.Helper()
	cmd := exec.Command(bin, args...)
	cmd.Env = append(os.Environ(), extraEnv...)
	var stdout, stderr strings.Builder
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	code := 0
	if err != nil {
		if exitErr, ok := err.(*exec.ExitError); ok {
			code = exitErr.ExitCode()
		} else {
			t.Fatalf("run grass %v: %v", args, err)
		}
	}
	return code, stdout.String(), stderr.String()
}

// tempLeftovers counts entries in dir whose name starts with prefix.
func tempLeftovers(t *testing.T, dir, prefix string) []string {
	t.Helper()
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("read %s: %v", dir, err)
	}
	var left []string
	for _, e := range entries {
		if strings.HasPrefix(e.Name(), prefix) {
			left = append(left, e.Name())
		}
	}
	return left
}

// TestRunCleansTempDirOnCompileFailure — audit F1: `grass run` on a
// file that fails to compile used to leak its temp dir in /tmp
// (os.Exit skipped the deferred RemoveAll). The temp dir must be
// gone even though compilation failed.
func TestRunCleansTempDirOnCompileFailure(t *testing.T) {
	work := t.TempDir()
	tmpRoot := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	bad := writeFile(t, work, "bad.grass", badQuoteSource)
	code, _, stderr := runGrass(t, grass,
		[]string{"TMPDIR=" + tmpRoot, "GRASS_GRASSC=" + grassc},
		"run", bad)
	if code != 1 {
		t.Fatalf("expected exit 1, got %d (stderr: %s)", code, stderr)
	}
	if !strings.Contains(stderr, "unterminated string") {
		t.Fatalf("expected unterminated-string diagnostic, got: %s", stderr)
	}
	if left := tempLeftovers(t, tmpRoot, "grass-run-"); len(left) != 0 {
		t.Fatalf("temp dir leaked on compile failure: %v", left)
	}
}

// TestCheckCleansTempDirOnCompileFailure — audit F1, same leak via
// `grass check`.
func TestCheckCleansTempDirOnCompileFailure(t *testing.T) {
	work := t.TempDir()
	tmpRoot := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	bad := writeFile(t, work, "bad.grass", badQuoteSource)
	code, _, _ := runGrass(t, grass,
		[]string{"TMPDIR=" + tmpRoot, "GRASS_GRASSC=" + grassc},
		"check", bad)
	if code != 1 {
		t.Fatalf("expected exit 1, got %d", code)
	}
	if left := tempLeftovers(t, tmpRoot, "grass-check-"); len(left) != 0 {
		t.Fatalf("temp dir leaked on check failure: %v", left)
	}
}

// TestRunCleansTempDirOnNonZeroProgramExit — audit F1, the third leak
// path: the built program exits non-zero. v0 programs always exit 0,
// so this uses a fake grassc that "compiles" to a script exiting 3.
func TestRunCleansTempDirOnNonZeroProgramExit(t *testing.T) {
	work := t.TempDir()
	tmpRoot := t.TempDir()
	grass := buildGrass(t, work)
	fake := filepath.Join(work, "fake-grassc")
	script := "#!/bin/sh\n" +
		"o=\"\"\nprev=\"\"\n" +
		"for a in \"$@\"; do if [ \"$prev\" = \"-o\" ]; then o=\"$a\"; fi; prev=\"$a\"; done\n" +
		"printf '#!/bin/sh\\nexit 3\\n' > \"$o\"\n" +
		"chmod +x \"$o\"\n" +
		"echo '{\"diagnostics\":[]}'\n"
	if err := os.WriteFile(fake, []byte(script), 0o755); err != nil {
		t.Fatalf("write fake grassc: %v", err)
	}
	hello := writeFile(t, work, "hello.grass", helloSource)
	code, _, _ := runGrass(t, grass,
		[]string{"TMPDIR=" + tmpRoot, "GRASS_GRASSC=" + fake},
		"run", hello)
	if code != 3 {
		t.Fatalf("expected the program's exit code 3, got %d", code)
	}
	if left := tempLeftovers(t, tmpRoot, "grass-run-"); len(left) != 0 {
		t.Fatalf("temp dir leaked on non-zero program exit: %v", left)
	}
}

// TestRunCleansTempDirOnSuccess — sanity: the happy path never
// leaked, and must still not leak after the F1 refactor.
func TestRunCleansTempDirOnSuccess(t *testing.T) {
	work := t.TempDir()
	tmpRoot := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	hello := writeFile(t, work, "hello.grass", helloSource)
	code, stdout, _ := runGrass(t, grass,
		[]string{"TMPDIR=" + tmpRoot, "GRASS_GRASSC=" + grassc},
		"run", hello)
	if code != 0 || stdout != "Hello, Grass\n" {
		t.Fatalf("expected exit 0 + Hello, Grass, got %d %q", code, stdout)
	}
	if left := tempLeftovers(t, tmpRoot, "grass-run-"); len(left) != 0 {
		t.Fatalf("temp dir leaked on success: %v", left)
	}
}

// TestBuildToDotO — audit F2, the headline case: `grass build -o
// hello.o` must leave a working executable called `hello.o` behind,
// not delete it and then claim success.
func TestBuildToDotO(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	hello := writeFile(t, work, "hello.grass", helloSource)
	out := filepath.Join(work, "hello.o")
	code, stdout, _ := runGrass(t, grass,
		[]string{"GRASS_GRASSC=" + grassc},
		"build", hello, "-o", out)
	if code != 0 {
		t.Fatalf("expected exit 0, got %d (stdout: %s)", code, stdout)
	}
	if !strings.Contains(stdout, "Built "+out) {
		t.Fatalf("expected 'Built %s', got: %s", out, stdout)
	}
	data, err := os.ReadFile(out)
	if err != nil || len(data) == 0 {
		t.Fatalf("hello.o missing or empty after build: %v", err)
	}
	run := exec.Command(out)
	progOut, err := run.Output()
	if err != nil {
		t.Fatalf("running hello.o: %v", err)
	}
	if string(progOut) != "Hello, Grass\n" {
		t.Fatalf("hello.o printed %q, want %q", progOut, "Hello, Grass\n")
	}
	// No intermediate object file left in the work dir.
	entries, _ := os.ReadDir(work)
	for _, e := range entries {
		if strings.Contains(e.Name(), "grassc-") {
			t.Fatalf("intermediate object left behind: %s", e.Name())
		}
	}
}

// TestBuildPreservesPreexistingObjectOnLinkFailure — audit F2, the
// related case: when linking fails, a pre-existing `<stem>.o` in the
// output directory must survive. The old code overwrote it with the
// new object and then deleted it.
func TestBuildPreservesPreexistingObjectOnLinkFailure(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	hello := writeFile(t, work, "hello.grass", helloSource)
	sentinel := filepath.Join(work, "hello.o")
	if err := os.WriteFile(sentinel, []byte("SENTINEL-NOT-A-PROGRAM"), 0o644); err != nil {
		t.Fatalf("write sentinel: %v", err)
	}
	code, _, _ := runGrass(t, grass,
		[]string{"GRASS_GRASSC=" + grassc, "CC=false"},
		"build", hello, "-o", sentinel)
	if code == 0 {
		t.Fatalf("expected build to fail with CC=false, got exit 0")
	}
	data, err := os.ReadFile(sentinel)
	if err != nil {
		t.Fatalf("sentinel hello.o was deleted on link failure: %v", err)
	}
	if string(data) != "SENTINEL-NOT-A-PROGRAM" {
		t.Fatalf("sentinel hello.o was overwritten on link failure: %q", data)
	}
}

// --- grassc lookup order (audit F3) ---
//
// The documented order is: $GRASS_GRASSC → next to the grass binary →
// PATH → ../compiler/target/release/grassc → ./grassc. These tests run
// the real built CLI as a subprocess in a controlled directory layout
// with fake grassc scripts that answer --version with a marker, so the
// test can tell exactly which grassc was picked.

// fakeGrassc writes an executable script that answers --version with
// the given marker.
func fakeGrassc(t *testing.T, path, marker string) {
	t.Helper()
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		t.Fatalf("mkdir for fake grassc: %v", err)
	}
	script := "#!/bin/sh\necho \"grassc " + marker + "\"\n"
	if err := os.WriteFile(path, []byte(script), 0o755); err != nil {
		t.Fatalf("write fake grassc: %v", err)
	}
}

// runVersion runs `grass version` in dir with exactly env (no
// inherited environment, so PATH and GRASS_GRASSC are fully
// controlled) and returns stdout.
func runVersion(t *testing.T, bin, dir string, env []string) string {
	t.Helper()
	cmd := exec.Command(bin, "version")
	cmd.Dir = dir
	cmd.Env = env
	out, err := cmd.Output()
	if err != nil {
		t.Fatalf("grass version: %v", err)
	}
	return string(out)
}

// lookupLayout builds the grass binary into work/bin/grass and
// returns work. The checkout layout is work/compiler/target/...,
// relative to the binary exactly as findGrassc computes it.
func lookupLayout(t *testing.T) (work, bin string) {
	t.Helper()
	work = t.TempDir()
	if err := os.MkdirAll(filepath.Join(work, "bin"), 0o755); err != nil {
		t.Fatalf("mkdir bin: %v", err)
	}
	return work, buildGrass(t, filepath.Join(work, "bin"))
}

// TestFindGrasscPathBeatsCheckout — audit F3: a PATH-installed grassc
// must win over a stale checkout build. The old code checked the
// checkout first and picked it instead.
func TestFindGrasscPathBeatsCheckout(t *testing.T) {
	work, bin := lookupLayout(t)
	fakeGrassc(t, filepath.Join(work, "compiler", "target", "release", "grassc"), "CHECKOUT")
	pathDir := filepath.Join(work, "pathbin")
	fakeGrassc(t, filepath.Join(pathDir, "grassc"), "PATH")
	out := runVersion(t, bin, work, []string{"PATH=" + pathDir})
	if !strings.Contains(out, "grassc PATH") {
		t.Fatalf("expected PATH grassc to win, got: %q", out)
	}
}

// TestFindGrasscDebugFallbackRemoved — audit F3: the undocumented
// ../compiler/target/debug/grassc fallback is gone. A debug-only
// grassc must NOT be found.
func TestFindGrasscDebugFallbackRemoved(t *testing.T) {
	work, bin := lookupLayout(t)
	fakeGrassc(t, filepath.Join(work, "compiler", "target", "debug", "grassc"), "DEBUG")
	emptyPath := filepath.Join(work, "emptybin")
	if err := os.MkdirAll(emptyPath, 0o755); err != nil {
		t.Fatalf("mkdir emptybin: %v", err)
	}
	out := runVersion(t, bin, work, []string{"PATH=" + emptyPath})
	if !strings.Contains(out, "grassc: not found") {
		t.Fatalf("expected debug grassc to be ignored, got: %q", out)
	}
}

// TestFindGrasscReleaseFallbackStillWorks — audit F3: with no
// installed grassc anywhere, the fresh-checkout release fallback
// (step 4) must still work.
func TestFindGrasscReleaseFallbackStillWorks(t *testing.T) {
	work, bin := lookupLayout(t)
	fakeGrassc(t, filepath.Join(work, "compiler", "target", "release", "grassc"), "CHECKOUT")
	emptyPath := filepath.Join(work, "emptybin")
	if err := os.MkdirAll(emptyPath, 0o755); err != nil {
		t.Fatalf("mkdir emptybin: %v", err)
	}
	out := runVersion(t, bin, work, []string{"PATH=" + emptyPath})
	if !strings.Contains(out, "grassc CHECKOUT") {
		t.Fatalf("expected checkout release grassc to be found, got: %q", out)
	}
}

// TestVersionRejectsExtraArgs — audit I1: `grass version` used to
// silently ignore extra arguments and exit 0.
func TestVersionRejectsExtraArgs(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	code, _, stderr := runGrass(t, bin, nil, "version", "extra")
	if code == 0 {
		t.Fatalf("grass version extra: expected non-zero exit, got 0")
	}
	if !strings.Contains(stderr, "takes no arguments") {
		t.Fatalf("expected 'takes no arguments' in stderr, got: %q", stderr)
	}
}

// TestFindGrasscEnvWinsOverAll — audit F3: $GRASS_GRASSC (step 1)
// beats PATH and checkout alike.
func TestFindGrasscEnvWinsOverAll(t *testing.T) {
	work, bin := lookupLayout(t)
	fakeGrassc(t, filepath.Join(work, "compiler", "target", "release", "grassc"), "CHECKOUT")
	pathDir := filepath.Join(work, "pathbin")
	fakeGrassc(t, filepath.Join(pathDir, "grassc"), "PATH")
	envFake := filepath.Join(work, "env-grassc")
	fakeGrassc(t, envFake, "ENV")
	out := runVersion(t, bin, work, []string{
		"PATH=" + pathDir,
		"GRASS_GRASSC=" + envFake,
	})
	if !strings.Contains(out, "grassc ENV") {
		t.Fatalf("expected GRASS_GRASSC to win, got: %q", out)
	}
}

func TestHelpRejectsExtraArgs(t *testing.T) {
	// Audit N3 (rounds 3-4): `grass --help extra` used to print
	// usage and exit 0, silently ignoring the extra argument.
	dir := t.TempDir()
	grass := buildGrass(t, dir)
	for _, args := range [][]string{{"--help", "extra"}, {"help", "extra"}, {"-h", "--typo"}} {
		cmd := exec.Command(grass, args...)
		out, err := cmd.CombinedOutput()
		if err == nil {
			t.Fatalf("grass %v: expected failure, got success:\n%s", args, out)
		}
		if code := cmd.ProcessState.ExitCode(); code != 2 {
			t.Fatalf("grass %v: exit code %d, want 2:\n%s", args, code, out)
		}
	}
}

func TestRunSignalExitCode(t *testing.T) {
	// Audit L3: a program killed by a signal (division-by-zero
	// trap) must report 128+signal, not 255.
	grassc := findGrasscForTest(t)
	dir := t.TempDir()
	grass := buildGrass(t, dir)
	src := filepath.Join(dir, "divzero.grass")
	if err := os.WriteFile(src, []byte("fn main() { print(1 / 0) }\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	cmd := exec.Command(grass, "run", src)
	cmd.Env = append(os.Environ(), "GRASS_GRASSC="+grassc)
	out, err := cmd.CombinedOutput()
	if err == nil {
		t.Fatalf("expected signal death, got success:\n%s", out)
	}
	code := cmd.ProcessState.ExitCode()
	if code < 128 || code == 255 {
		t.Fatalf("exit code %d, want 128+signal:\n%s", code, out)
	}
}

func TestFormatGrass(t *testing.T) {
	src := "fn main() {\n        x := 1\n\n\nprint(x)   \n}\n"
	want := "fn main() {\n    x := 1\n\n    print(x)\n}\n"
	if got := formatGrass(src); got != want {
		t.Errorf("formatGrass = %q, want %q", got, want)
	}
	// Braces in strings/comments do not change depth.
	src2 := "fn main() {\nprint(\"} # {\")\nprint(1)\n}\n"
	want2 := "fn main() {\n    print(\"} # {\")\n    print(1)\n}\n"
	if got := formatGrass(src2); got != want2 {
		t.Errorf("formatGrass strings = %q, want %q", got, want2)
	}
}

// TestInteractiveFlagInertUnderRC — v2.0.0: --interactive is
// accepted but inert. No dialog, no grass.policy written, sharing
// semantics, one inert note on stderr.
func TestInteractiveFlagInertUnderRC(t *testing.T) {
	grassc := findGrasscForTest(t)
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	src := writeFile(t, dir, "pick.grass",
		"fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { m := [[1]]; r := pick(false, [9], m); r[0] = 5; print(m[0]); print(r) }\n")
	code, stdout, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "run", "--interactive", src)
	if code != 0 || stdout != "[5]\n[5]\n" {
		t.Fatalf("code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	if !strings.Contains(stderr, "inert since v2.0.0") {
		t.Fatalf("inert note missing:\n%s", stderr)
	}
	if strings.Contains(stderr, "Your choice") {
		t.Fatalf("dialog still asks:\n%s", stderr)
	}
	if _, err := os.Stat(filepath.Join(dir, "grass.policy")); !os.IsNotExist(err) {
		t.Fatalf("grass.policy was written under RC (err=%v)", err)
	}
}

// TestDanglingPolicySymlinkErrors — audit SA7-8: a dangling
// grass.policy symlink is an error, not silently "no policy".
func TestDanglingPolicySymlinkErrors(t *testing.T) {
	grassc := findGrasscForTest(t)
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	src := writeFile(t, dir, "hello.grass", helloSource)
	if err := os.Symlink(filepath.Join(dir, "nope"), filepath.Join(dir, "grass.policy")); err != nil {
		t.Skipf("symlink: %v", err)
	}
	code, _, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "check", src)
	if code == 0 {
		t.Fatalf("dangling policy symlink silently accepted; stderr:\n%s", stderr)
	}
}

// TestPolicyFileInertUnderRC — v2.0.0: a recorded clone policy is
// validated then ignored; sharing semantics apply, with an inert
// note instead of a downgrade disclosure.
func TestPolicyFileInertUnderRC(t *testing.T) {
	grassc := findGrasscForTest(t)
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	src := writeFile(t, dir, "pick.grass",
		"fn pick(c, x, m) => if c { x } else { m[0] }\nfn main() { m := [[1]]; r := pick(false, [9], m); r[0] = 5; print(m[0]) }\n")
	writeFile(t, dir, "grass.policy", "ambiguous-ownership = \"clone\"\n")
	code, stdout, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "run", src)
	if code != 0 || stdout != "[5]\n" {
		t.Fatalf("code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	if !strings.Contains(stderr, "inert since v2.0.0") {
		t.Fatalf("policy inert note missing:\n%s", stderr)
	}
	if strings.Contains(stderr, "actually ran") || strings.Contains(stderr, "boundary-clone") {
		t.Fatalf("stale decision note under RC:\n%s", stderr)
	}
}

// TestNoDecisionNotesUnderRC — v2.0.0: shapes that used to
// announce declared-leak / boundary-clone now run silently with
// sharing semantics.
func TestNoDecisionNotesUnderRC(t *testing.T) {
	grassc := findGrasscForTest(t)
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	src := writeFile(t, dir, "sa82.grass",
		"fn f(x) { b := [[0]]; for e in [[x]] { b = e } return b }\nfn main() { r := f([7]); print(r[0]) }\n")
	code, stdout, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "run", src)
	if code != 0 || stdout != "[7]\n" {
		t.Fatalf("code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	if stderr != "" {
		t.Fatalf("expected silent stderr under RC, got:\n%s", stderr)
	}
	src = writeFile(t, dir, "clone.grass",
		"fn f(a, c) { x := [3]; return if c { a } else { x } }\nfn main() { m := [[1]]; r := f(m[0], true); r[0] = 99; print(m[0]); print(r) }\n")
	code, stdout, stderr = runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "run", src)
	if code != 0 || stdout != "[99]\n[99]\n" {
		t.Fatalf("code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	if stderr != "" {
		t.Fatalf("expected silent stderr under RC, got:\n%s", stderr)
	}
}

// TestStrictFlagInertUnderRC — v2.0.0: --strict no longer
// refuses ambiguous shapes; it compiles with sharing semantics.
func TestStrictFlagInertUnderRC(t *testing.T) {
	grassc := findGrasscForTest(t)
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	src := writeFile(t, dir, "amb.grass",
		"fn main() { m := [[1], [2]]; x := [9]; b := if 1 > 2 { x } else { m[0] }; b[0] = 5; print(m[0]); print(b) }\n")
	code, stdout, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "run", "--strict", src)
	if code != 0 || stdout != "[5]\n[5]\n" {
		t.Fatalf("code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	if !strings.Contains(stderr, "inert since v2.0.0") {
		t.Fatalf("inert note missing:\n%s", stderr)
	}
}

// TestVersionIsCurrent — current release version.
func TestVersionIsCurrent(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	code, stdout, _ := runGrass(t, bin, nil, "version")
	if code != 0 || !strings.Contains(stdout, "grass 3.12.0") {
		t.Fatalf("code=%d stdout=%q, want grass 3.12.0", code, stdout)
	}
}

// TestColorPolicy — v3.1.0 design system: color only on a
// tty, NO_COLOR (any value, even empty) and TERM=dumb win.
func TestColorPolicy(t *testing.T) {
	env := func(pairs map[string]string) func(string) (string, bool) {
		return func(k string) (string, bool) { v, ok := pairs[k]; return v, ok }
	}
	cases := []struct {
		tty  bool
		env  map[string]string
		want bool
	}{
		{true, nil, true},
		{true, map[string]string{"TERM": "xterm-256color"}, true},
		{false, nil, false},
		{false, map[string]string{"TERM": "xterm-256color"}, false},
		{true, map[string]string{"NO_COLOR": "1"}, false},
		{true, map[string]string{"NO_COLOR": ""}, false},
		{true, map[string]string{"TERM": "dumb"}, false},
	}
	for i, c := range cases {
		if got := colorEnabled(c.tty, env(c.env)); got != c.want {
			t.Errorf("case %d: colorEnabled(%v, %v) = %v, want %v",
				i, c.tty, c.env, got, c.want)
		}
	}
	// Disabled theme is byte-identical plain text.
	if got := (theme{}).wordmark("grass."); got != "grass." {
		t.Errorf("plain wordmark = %q", got)
	}
	if strings.Contains(usage(), "\x1b") {
		t.Errorf("plain usage carries escapes:\n%q", usage())
	}
	// Identity lines fit a 360px Termux screen (~44 cells).
	for _, line := range strings.Split(usage(), "\n") {
		if len(line) > 48 {
			t.Errorf("usage line too wide (%d): %q", len(line), line)
		}
	}
}

// TestHelpAndVersionPlainShape — v3.1.0: captured (non-tty)
// help/version are plain, no escapes under NO_COLOR or
// TERM=dumb either; version keeps its parseable first lines
// and adds environment info after them.
func TestHelpAndVersionPlainShape(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	for _, extra := range [][]string{
		{"GRASS_GRASSC=" + grassc},
		{"GRASS_GRASSC=" + grassc, "NO_COLOR=1"},
		{"GRASS_GRASSC=" + grassc, "TERM=dumb"},
	} {
		code, stdout, _ := runGrass(t, bin, extra, "--help")
		if code != 0 || strings.Contains(stdout, "\x1b") {
			t.Fatalf("help code=%d escapes=%v:\n%q", code,
				strings.Contains(stdout, "\x1b"), stdout)
		}
		for _, want := range []string{
			"grass.\n", "Native toolchain v3.12.0\n", rule + "\n",
			"Memory safe. Developer sane.\n", "Touch grass.\n",
			"grass run <file.grass>", "grass version",
		} {
			if !strings.Contains(stdout, want) {
				t.Fatalf("help missing %q:\n%s", want, stdout)
			}
		}
		code, stdout, _ = runGrass(t, bin, extra, "version")
		if code != 0 || strings.Contains(stdout, "\x1b") {
			t.Fatalf("version code=%d:\n%q", code, stdout)
		}
		lines := strings.Split(strings.TrimRight(stdout, "\n"), "\n")
		if len(lines) != 4 || lines[0] != "grass 3.12.0" ||
			lines[1] != "grassc 3.12.0" ||
			!strings.HasPrefix(lines[2], "platform  ") ||
			lines[3] != "compiler  "+grassc {
			t.Fatalf("version shape changed:\n%q", stdout)
		}
	}
	// No command: same welcome, stderr, exit 2 (unchanged).
	code, stdout, stderr := runGrass(t, bin, nil)
	if code != 2 || stdout != "" || !strings.HasPrefix(stderr, "grass.\n") {
		t.Fatalf("bare grass code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
}

// TestRunOutputUntouchedByIdentity — v3.1.0: identity never
// pollutes program output; run stays minimal and exact.
func TestRunOutputUntouchedByIdentity(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	hello := writeFile(t, dir, "hello.grass", helloSource)
	code, stdout, stderr := runGrass(t, bin,
		[]string{"GRASS_GRASSC=" + grassc, "NO_COLOR=1"}, "run", hello)
	if code != 0 || stdout != "Hello, Grass\n" || stderr != "" {
		t.Fatalf("code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
}

// TestFindGrasscEnvDirectoryRejected — audit SEC9-7:
// GRASS_GRASSC pointing at a directory must error clearly, not
// fork/exec a directory.
func TestFindGrasscEnvDirectoryRejected(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	src := writeFile(t, dir, "hello.grass", helloSource)
	code, _, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + dir}, "check", src)
	if code == 0 {
		t.Fatalf("GRASS_GRASSC=<dir> accepted; stderr:\n%s", stderr)
	}
	if !strings.Contains(stderr, "GRASS_GRASSC") || strings.Contains(stderr, "fork/exec") {
		t.Fatalf("unclear GRASS_GRASSC error:\n%s", stderr)
	}
}

// TestFmtNonRegularIsCleanError — v3.8.1 MEDIUM class:
// fmt on a /dev/zero symlink must error cleanly, not read
// forever (bounded regular-file read).
func TestFmtNonRegularIsCleanError(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	link := filepath.Join(dir, "zero.grass")
	if err := os.Symlink("/dev/zero", link); err != nil {
		t.Skipf("symlink: %v", err)
	}
	code, _, stderr := runGrass(t, bin, nil, "fmt", "--check", link)
	if code == 0 || !strings.Contains(stderr, "not a regular file") {
		t.Fatalf("code=%d stderr=%q, want clean non-regular error", code, stderr)
	}
}

// TestCmdTestRunsAssertFiles — CP6: grass test runs
// *_test.grass sorted, PASS/FAIL + summary, exit 1 on fail.
func TestCmdTestRunsAssertFiles(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	writeFile(t, dir, "a_test.grass", "fn main() { print(assert(1 + 1 == 2, \"add\")) }\n")
	writeFile(t, dir, "b_test.grass", "fn main() { print(assert(1 == 2, \"nope\")) }\n")
	code, stdout, _ := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", dir)
	if code != 1 || !strings.Contains(stdout, "PASS ") ||
		!strings.Contains(stdout, "FAIL ") ||
		!strings.Contains(stdout, "assertion failed at ") ||
		!strings.Contains(stdout, "1/2 tests passed") {
		t.Fatalf("code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", filepath.Join(dir, "a_test.grass"))
	if code != 0 || !strings.Contains(stdout, "1/1 tests passed") {
		t.Fatalf("single code=%d stdout:\n%s", code, stdout)
	}
	empty := t.TempDir()
	code, _, _ = runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", empty)
	if code != 2 {
		t.Fatalf("empty dir code=%d, want 2", code)
	}
}

// TestCmdTestSymlinkFollowedBrokenLoud — CP6 LOW fix
// (v3.12): a symlinked *_test.grass to a regular file is
// run, not silently skipped; a broken *_test.grass link
// is a loud SKIP and fails the run even when tests pass.
func TestCmdTestSymlinkFollowedBrokenLoud(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	real := writeFile(t, dir, "real.grass", "fn main() { print(assert(2 == 2, \"two\")) }\n")
	if err := os.Symlink(real, filepath.Join(dir, "linked_test.grass")); err != nil {
		t.Skipf("symlink: %v", err)
	}
	code, stdout, _ := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		!strings.Contains(stdout, "linked_test.grass") ||
		!strings.Contains(stdout, "1/1 tests passed") {
		t.Fatalf("symlink code=%d stdout:\n%s", code, stdout)
	}
	if err := os.Symlink(filepath.Join(dir, "gone.grass"), filepath.Join(dir, "broken_test.grass")); err != nil {
		t.Skipf("symlink: %v", err)
	}
	code, stdout, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", dir)
	if code != 1 || !strings.Contains(stderr, "SKIP ") ||
		!strings.Contains(stderr, "broken_test.grass") ||
		!strings.Contains(stdout, "1/1 tests passed") {
		t.Fatalf("broken code=%d stdout:\n%s\nstderr:\n%s", code, stdout, stderr)
	}
}

// TestFmtMultiTargetDirStdin — CP7 (v3.12): fmt takes
// several files and directories, --check reports every
// unformatted file, '-' formats stdin to stdout.
func TestFmtMultiTargetDirStdin(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	a := writeFile(t, dir, "a.grass", "fn main() {\nprint(1)\n}\n")
	b := writeFile(t, dir, "b.grass", "fn main() {\nprint(2)\n}\n")
	writeFile(t, dir, "note.txt", "not grass\n")
	code, _, stderr := runGrass(t, bin, nil, "fmt", "--check", dir)
	if code != 1 || !strings.Contains(stderr, "a.grass is not formatted") ||
		!strings.Contains(stderr, "b.grass is not formatted") {
		t.Fatalf("check dir code=%d stderr:\n%s", code, stderr)
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", a, b, a)
	if code != 0 {
		t.Fatalf("fmt multi code=%d stderr:\n%s", code, stderr)
	}
	for path, want := range map[string]string{
		a: "fn main() {\n    print(1)\n}\n",
		b: "fn main() {\n    print(2)\n}\n",
	} {
		got, err := os.ReadFile(path)
		if err != nil || string(got) != want {
			t.Fatalf("%s = %q err=%v, want %q", path, got, err, want)
		}
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", "--check", dir)
	if code != 0 {
		t.Fatalf("check after fmt code=%d stderr:\n%s", code, stderr)
	}
	cmd := exec.Command(bin, "fmt", "-")
	cmd.Stdin = strings.NewReader("fn main() {\nprint(3) # three\n}\n")
	out, err := cmd.Output()
	if err != nil || string(out) != "fn main() {\n    print(3) # three\n}\n" {
		t.Fatalf("fmt stdin out=%q err=%v", out, err)
	}
	code, _, _ = runGrass(t, bin, nil, "fmt", "--check", "-")
	if code != 2 {
		t.Fatalf("fmt --check - code=%d, want 2", code)
	}
	code, _, _ = runGrass(t, bin, nil, "fmt", "--typo", a)
	if code != 2 {
		t.Fatalf("fmt --typo code=%d, want 2", code)
	}
}

// TestEditorHighlightingCoversLexerKeywords — CP7
// (v3.12): every keyword in compiler/src/lexer.rs must
// appear in both editor files, so highlighting cannot
// drift behind the language silently.
func TestEditorHighlightingCoversLexerKeywords(t *testing.T) {
	lexer, err := os.ReadFile("../../compiler/src/lexer.rs")
	if err != nil {
		t.Fatalf("read lexer: %v", err)
	}
	re := regexp.MustCompile(`"([a-z_]+)" => TokenKind::`)
	matches := re.FindAllStringSubmatch(string(lexer), -1)
	if len(matches) < 70 {
		t.Fatalf("only %d lexer keywords found; regex stale?", len(matches))
	}
	for _, path := range []string{
		"../../editors/vim/syntax/grass.vim",
		"../../editors/nano/grass.nanorc",
	} {
		data, err := os.ReadFile(path)
		if err != nil {
			t.Fatalf("read %s: %v", path, err)
		}
		for _, m := range matches {
			word := regexp.MustCompile(`\b` + m[1] + `\b`)
			if !word.Match(data) {
				t.Errorf("%s missing lexer keyword %q", path, m[1])
			}
		}
	}
}
