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
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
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
		t.Fatalf("symlink: %v", err)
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

// TestVersionIsCurrent — current release version. The public
// release line restarts at v1.0.0 (§105): CLI, compiler, VS Code
// extension, and the npm wrapper must all carry the same pin, and
// the wrapper/workflow asset contract must name the same targets.
func TestVersionIsCurrent(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	code, stdout, _ := runGrass(t, bin, nil, "version")
	if code != 0 || !strings.Contains(stdout, "grass 1.4.0") {
		t.Fatalf("code=%d stdout=%q, want grass 1.4.0", code, stdout)
	}
	npmRaw, err := os.ReadFile(filepath.Join("..", "..", "npm", "package.json"))
	if err != nil {
		t.Fatalf("read npm/package.json: %v", err)
	}
	var npmPkg struct {
		Name    string            `json:"name"`
		Version string            `json:"version"`
		Bin     map[string]string `json:"bin"`
		Files   []string          `json:"files"`
		Scripts map[string]string `json:"scripts"`
	}
	if err := json.Unmarshal(npmRaw, &npmPkg); err != nil {
		t.Fatalf("parse npm/package.json: %v", err)
	}
	if npmPkg.Name != "grass-lang" || npmPkg.Version != version ||
		npmPkg.Bin["grass"] != "bin/grass.js" {
		t.Fatalf("npm package = %+v, want grass-lang %s with grass bin", npmPkg, version)
	}
	// The pinned archive+binary hashes ship inside the
	// package (audit A-M2/A-M1-R): without the file in
	// `files`, the published wrapper would carry no pin
	// and refuse. And publish cannot skip the pin gate
	// (audit A-M2-R): prepublishOnly runs check-pins,
	// which refuses empty/incomplete pins, and the gate
	// script itself ships in the package.
	for _, want := range []string{"pinned-hashes.json", "scripts/check-pins.js"} {
		found := false
		for _, file := range npmPkg.Files {
			if file == want {
				found = true
			}
		}
		if !found {
			t.Fatalf("npm files %v missing %s", npmPkg.Files, want)
		}
	}
	if !strings.Contains(npmPkg.Scripts["prepublishOnly"], "check-pins.js") {
		t.Fatalf("npm prepublishOnly %q missing check-pins gate", npmPkg.Scripts["prepublishOnly"])
	}
	// Release workflow trust split (audit B1/B2/B3): a
	// test gate before build, no clobbering published
	// assets, and the write job executes no repo code.
	workflowRaw, err := os.ReadFile(filepath.Join("..", "..", ".github", "workflows", "release.yml"))
	if err != nil {
		t.Fatalf("read release workflow: %v", err)
	}
	workflow := string(workflowRaw)
	for _, want := range []string{"needs: test", "needs: build", "--verify-tag", "refusing to clobber", "make-pinned-hashes.py", "dist/pinned-hashes.json"} {
		if !strings.Contains(workflow, want) {
			t.Fatalf("release workflow missing %q", want)
		}
	}
	if strings.Contains(workflow, "--clobber") {
		t.Fatalf("release workflow still clobbers published assets")
	}
	publish := workflow[strings.Index(workflow, "publish:"):]
	if strings.Contains(publish, "actions/checkout") {
		t.Fatalf("publish job checks out repository code")
	}
	for _, rel := range []string{
		filepath.Join("..", "..", "npm", "lib", "run.js"),
		filepath.Join("..", "..", ".github", "workflows", "release.yml"),
		filepath.Join("..", "..", "scripts", "package-release.py"),
	} {
		raw, err := os.ReadFile(rel)
		if err != nil {
			t.Fatalf("read %s: %v", rel, err)
		}
		for _, want := range []string{"linux-x64", "linux-arm64", "android-arm64", "SHA256SUMS"} {
			if rel == filepath.Join("..", "..", "scripts", "package-release.py") &&
				want == "SHA256SUMS" {
				continue
			}
			if !strings.Contains(string(raw), want) {
				t.Fatalf("%s missing release contract %q", rel, want)
			}
		}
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
			"grass.\n", "Native toolchain v1.4.0\n", rule + "\n",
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
		if len(lines) != 4 || lines[0] != "grass 1.4.0" ||
			lines[1] != "grassc 1.4.0" ||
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
		t.Fatalf("symlink: %v", err)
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
		t.Fatalf("symlink: %v", err)
	}
	code, stdout, _ := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		!strings.Contains(stdout, "linked_test.grass") ||
		!strings.Contains(stdout, "1/1 tests passed") {
		t.Fatalf("symlink code=%d stdout:\n%s", code, stdout)
	}
	if err := os.Symlink(filepath.Join(dir, "gone.grass"), filepath.Join(dir, "broken_test.grass")); err != nil {
		t.Fatalf("symlink: %v", err)
	}
	code, stdout, stderr := runGrass(t, bin, []string{"GRASS_GRASSC=" + grassc}, "test", dir)
	if code != 1 || !strings.Contains(stderr, "SKIP ") ||
		!strings.Contains(stderr, "broken_test.grass") ||
		!strings.Contains(stdout, "CACHED ") ||
		!strings.Contains(stdout, "1/1 tests passed (1 cached)") {
		t.Fatalf("broken code=%d stdout:\n%s\nstderr:\n%s", code, stdout, stderr)
	}
}

// TestCmdTestCacheSkipUnchanged — v3.15: an unchanged
// pass (test file + transitive imports) is skipped as
// CACHED; an import change reruns exactly its
// dependents; a failure evicts the entry; a corrupt
// cache reruns everything; --no-cache neither reads
// nor writes the cache.
func TestCmdTestCacheSkipUnchanged(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	writeFile(t, dir, "lib.grass", "fn double(x) => x * 2\n")
	writeFile(t, dir, "a_test.grass",
		"import \"lib.grass\"\nfn main() { print(assert(double(2) == 4, \"double\")) }\n")
	writeFile(t, dir, "b_test.grass",
		"fn main() { print(assert(1 == 1, \"one\")) }\n")
	cachePath := filepath.Join(dir, ".grass-test-cache.json")

	code, stdout, _ := runGrass(t, bin, env, "test", dir)
	if code != 0 || strings.Count(stdout, "PASS ") != 2 ||
		!strings.Contains(stdout, "2/2 tests passed") ||
		strings.Contains(stdout, "cached") {
		t.Fatalf("first code=%d stdout:\n%s", code, stdout)
	}
	raw, err := os.ReadFile(cachePath)
	if err != nil || !strings.Contains(string(raw), `"a_test.grass"`) ||
		!strings.Contains(string(raw), `"b_test.grass"`) {
		t.Fatalf("cache file err=%v content:\n%s", err, raw)
	}

	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || strings.Count(stdout, "CACHED ") != 2 ||
		strings.Contains(stdout, "PASS ") ||
		!strings.Contains(stdout, "2/2 tests passed (2 cached)") {
		t.Fatalf("second code=%d stdout:\n%s", code, stdout)
	}

	// Import change: a reruns and fails, b stays cached,
	// and a's entry is evicted.
	writeFile(t, dir, "lib.grass", "fn double(x) => x * 3\n")
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 1 || !strings.Contains(stdout, "FAIL ") ||
		!strings.Contains(stdout, "a_test.grass") ||
		strings.Count(stdout, "CACHED ") != 1 ||
		!strings.Contains(stdout, "1/2 tests passed (1 cached)") {
		t.Fatalf("import change code=%d stdout:\n%s", code, stdout)
	}
	raw, err = os.ReadFile(cachePath)
	if err != nil || strings.Contains(string(raw), `"a_test.grass"`) ||
		!strings.Contains(string(raw), `"b_test.grass"`) {
		t.Fatalf("cache after fail err=%v content:\n%s", err, raw)
	}

	// Restoring the import reruns a (entry was evicted),
	// it does not resurrect the old pass.
	writeFile(t, dir, "lib.grass", "fn double(x) => x * 2\n")
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || strings.Count(stdout, "PASS ") != 1 ||
		strings.Count(stdout, "CACHED ") != 1 {
		t.Fatalf("restored code=%d stdout:\n%s", code, stdout)
	}

	// Corrupt cache: everything reruns, exit still 0,
	// and the cache is rewritten valid.
	if err := os.WriteFile(cachePath, []byte("not json{"), 0o644); err != nil {
		t.Fatalf("corrupt cache: %v", err)
	}
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || strings.Count(stdout, "PASS ") != 2 ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("corrupt code=%d stdout:\n%s", code, stdout)
	}
	raw, err = os.ReadFile(cachePath)
	if err != nil || !strings.Contains(string(raw), `"a_test.grass"`) {
		t.Fatalf("cache after corrupt err=%v content:\n%s", err, raw)
	}

	// --no-cache runs everything and leaves the cache
	// byte-identical.
	code, stdout, _ = runGrass(t, bin, env, "test", "--no-cache", dir)
	if code != 0 || strings.Count(stdout, "PASS ") != 2 ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("no-cache code=%d stdout:\n%s", code, stdout)
	}
	after, err := os.ReadFile(cachePath)
	if err != nil || string(after) != string(raw) {
		t.Fatalf("no-cache rewrote cache err=%v\nbefore:\n%s\nafter:\n%s", err, raw, after)
	}

	// --no-cache in a fresh directory creates no cache.
	fresh := t.TempDir()
	writeFile(t, fresh, "only_test.grass",
		"fn main() { print(assert(2 == 2, \"two\")) }\n")
	code, stdout, _ = runGrass(t, bin, env, "test", "--no-cache", fresh)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("fresh no-cache code=%d stdout:\n%s", code, stdout)
	}
	if _, err := os.Stat(filepath.Join(fresh, ".grass-test-cache.json")); !os.IsNotExist(err) {
		t.Fatalf("fresh no-cache created a cache file (stat err=%v)", err)
	}
}

// TestCmdTestCacheCompileInputsAndMerge — v3.15.1:
// the three cache MEDIUMs. Compile inputs are hashed
// (CC, grass.policy), a deps failure evicts, and
// concurrent runs merge deltas instead of writing
// back a stale snapshot.
func TestCmdTestCacheCompileInputsAndMerge(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	writeFile(t, dir, "a_test.grass",
		"fn main() { print(assert(1 == 1, \"one\")) }\n")
	cachePath := filepath.Join(dir, ".grass-test-cache.json")

	code, stdout, _ := runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("first code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "CACHED ") {
		t.Fatalf("second code=%d stdout:\n%s", code, stdout)
	}

	// CC is a compile input: a pass recorded under cc
	// must not hit under CC=/bin/false.
	code, stdout, _ = runGrass(t, bin,
		append(env, "CC=/bin/false"), "test", dir)
	if code != 1 || strings.Contains(stdout, "CACHED ") ||
		!strings.Contains(stdout, "FAIL ") {
		t.Fatalf("CC change code=%d stdout:\n%s", code, stdout)
	}

	// grass.policy beside the test is a compile input:
	// an invalid one after a pass reruns and fails.
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("repass code=%d stdout:\n%s", code, stdout)
	}
	writeFile(t, dir, "grass.policy", "not a policy {\n")
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 1 || strings.Contains(stdout, "CACHED ") {
		t.Fatalf("invalid policy code=%d stdout:\n%s", code, stdout)
	}
	if err := os.Remove(filepath.Join(dir, "grass.policy")); err != nil {
		t.Fatalf("remove policy: %v", err)
	}

	// A deps failure (missing import) evicts: restoring
	// the source reruns, never resurrects CACHED.
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("repass2 code=%d stdout:\n%s", code, stdout)
	}
	writeFile(t, dir, "a_test.grass",
		"import \"missing.grass\"\nfn main() { print(1) }\n")
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 1 || !strings.Contains(stdout, "FAIL ") {
		t.Fatalf("deps break code=%d stdout:\n%s", code, stdout)
	}
	raw, err := os.ReadFile(cachePath)
	if err != nil || strings.Contains(string(raw), `"a_test.grass"`) {
		t.Fatalf("deps failure did not evict err=%v cache:\n%s", err, raw)
	}
	writeFile(t, dir, "a_test.grass",
		"fn main() { print(assert(1 == 1, \"one\")) }\n")
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("restored code=%d stdout:\n%s", code, stdout)
	}

	// Concurrent single-file runs in one directory merge:
	// neither run's entry is lost to the other's save.
	writeFile(t, dir, "b_test.grass",
		"fn main() { print(assert(2 == 2, \"two\")) }\n")
	if err := os.Remove(cachePath); err != nil {
		t.Fatalf("remove cache: %v", err)
	}
	errs := make(chan error, 2)
	for _, name := range []string{"a_test.grass", "b_test.grass"} {
		go func(name string) {
			cmd := exec.Command(bin, "test", filepath.Join(dir, name))
			cmd.Env = append(os.Environ(), env...)
			errs <- cmd.Run()
		}(name)
	}
	for range 2 {
		if err := <-errs; err != nil {
			t.Fatalf("concurrent run: %v", err)
		}
	}
	raw, err = os.ReadFile(cachePath)
	if err != nil || !strings.Contains(string(raw), `"a_test.grass"`) ||
		!strings.Contains(string(raw), `"b_test.grass"`) {
		t.Fatalf("concurrent merge lost an entry err=%v cache:\n%s", err, raw)
	}
}

// TestCmdTestCacheEmptyCCAndDriverEnv — v3.18.1:
// present-empty CC is not absent CC (grassc runs ""
// and the link fails; the cache used to normalize
// both to cc and report CACHED), and the driver
// environment (LIBRARY_PATH, PATH) is hashed, so a
// changed driver env reruns instead of hitting.
func TestCmdTestCacheEmptyCCAndDriverEnv(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	writeFile(t, dir, "a_test.grass",
		"fn main() { print(assert(1 == 1, \"one\")) }\n")

	code, stdout, _ := runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("first code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "CACHED ") {
		t.Fatalf("second code=%d stdout:\n%s", code, stdout)
	}

	// CC='' must rerun and fail, never hit the pass
	// recorded under the absent-CC default.
	code, stdout, _ = runGrass(t, bin,
		append(env, "CC="), "test", dir)
	if code != 1 || strings.Contains(stdout, "CACHED ") ||
		!strings.Contains(stdout, "FAIL ") {
		t.Fatalf("empty CC code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("repass code=%d stdout:\n%s", code, stdout)
	}

	// A driver-env change reruns (and passes: a bogus
	// LIBRARY_PATH entry does not break the link);
	// the same value again hits; a different value
	// reruns again.
	libA := append(env, "LIBRARY_PATH=/nonexistent-grass-a")
	code, stdout, _ = runGrass(t, bin, libA, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("LIBRARY_PATH A code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, libA, "test", dir)
	if code != 0 || !strings.Contains(stdout, "CACHED ") {
		t.Fatalf("LIBRARY_PATH A again code=%d stdout:\n%s", code, stdout)
	}
	libB := append(env, "LIBRARY_PATH=/nonexistent-grass-b")
	code, stdout, _ = runGrass(t, bin, libB, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("LIBRARY_PATH B code=%d stdout:\n%s", code, stdout)
	}

	// PATH is hashed too (driver subtool lookup), even
	// when the resolved cc is unchanged.
	pathEnv := append(libB, "PATH="+os.Getenv("PATH")+":/nonexistent-grass")
	code, stdout, _ = runGrass(t, bin, pathEnv, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("PATH change code=%d stdout:\n%s", code, stdout)
	}
}

// TestCmdTestCacheDependencyOutputEnv — v3.18.2:
// DEPENDENCIES_OUTPUT/SUNPRO_DEPENDENCIES were not
// hashed, so a pass reported CACHED under a driver
// environment where gcc fails compiling the
// embedded runtimes (unwritable dependency file).
// Machinery-owned namespaces are hashed by prefix
// too, so a GCC_* variable appearing, changing, or
// disappearing reruns instead of hitting.
func TestCmdTestCacheDependencyOutputEnv(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	// args() pulls in sys_runtime.c, so the link
	// compiles C and the dependency-output variables
	// can bite; a link-only test would not feel them.
	writeFile(t, dir, "a_test.grass",
		"fn main() { print(assert(len(args()) >= 0, \"args\")) }\n")

	code, stdout, _ := runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") {
		t.Fatalf("first code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "CACHED ") {
		t.Fatalf("second code=%d stdout:\n%s", code, stdout)
	}

	// Probe whether this platform's cc actually fails
	// on an unwritable dependency file (gcc does;
	// a driver that ignores the variable must still
	// rerun, just pass).
	probe := writeFile(t, dir, "probe.c", "int main(void) { return 0; }\n")
	probeCmd := exec.Command("cc", probe, "-o", filepath.Join(dir, "probe"))
	probeCmd.Env = append(os.Environ(),
		"DEPENDENCIES_OUTPUT=/nonexistent-grass-dir/deps.d")
	driverFails := probeCmd.Run() != nil

	for _, name := range []string{
		"DEPENDENCIES_OUTPUT", "SUNPRO_DEPENDENCIES",
	} {
		bad := append(env, name+"=/nonexistent-grass-dir/deps.d")
		code, stdout, _ = runGrass(t, bin, bad, "test", dir)
		if strings.Contains(stdout, "CACHED ") {
			t.Fatalf("%s hit cache stdout:\n%s", name, stdout)
		}
		if driverFails && (code != 1 ||
			!strings.Contains(stdout, "FAIL ")) {
			t.Fatalf("%s code=%d stdout:\n%s", name, code, stdout)
		}
		if !driverFails && (code != 0 ||
			!strings.Contains(stdout, "PASS ")) {
			t.Fatalf("%s code=%d stdout:\n%s", name, code, stdout)
		}
		// The failure (or pass) evicted/recorded under
		// its own hash; the clean env reruns and passes.
		code, stdout, _ = runGrass(t, bin, env, "test", dir)
		if code != 0 || !strings.Contains(stdout, "PASS ") {
			t.Fatalf("repass after %s code=%d stdout:\n%s",
				name, code, stdout)
		}
	}

	// Prefix namespaces: appearing, changing, and
	// disappearing all rerun; the same value hits.
	probeEnv := append(env, "GCC_GRASS_PROBE=1")
	code, stdout, _ = runGrass(t, bin, probeEnv, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("prefix appear code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, probeEnv, "test", dir)
	if code != 0 || !strings.Contains(stdout, "CACHED ") {
		t.Fatalf("prefix same code=%d stdout:\n%s", code, stdout)
	}
	probeEnv = append(env, "GCC_GRASS_PROBE=2")
	code, stdout, _ = runGrass(t, bin, probeEnv, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("prefix change code=%d stdout:\n%s", code, stdout)
	}
	code, stdout, _ = runGrass(t, bin, env, "test", dir)
	if code != 0 || !strings.Contains(stdout, "PASS ") ||
		strings.Contains(stdout, "CACHED ") {
		t.Fatalf("prefix disappear code=%d stdout:\n%s", code, stdout)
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
// (v3.12; bidirectional v3.13): editor keyword lists
// must equal the lexer keyword set exactly, so
// highlighting can drift neither behind nor ahead.
func TestEditorHighlightingCoversLexerKeywords(t *testing.T) {
	lexer, err := os.ReadFile("../../compiler/src/lexer.rs")
	if err != nil {
		t.Fatalf("read lexer: %v", err)
	}
	re := regexp.MustCompile(`"([a-zA-Z0-9_]+)" => TokenKind::`)
	matches := re.FindAllStringSubmatch(string(lexer), -1)
	if len(matches) < 70 {
		t.Fatalf("only %d lexer keywords found; regex stale?", len(matches))
	}
	lexerWords := map[string]bool{}
	for _, m := range matches {
		lexerWords[m[1]] = true
	}
	// Bidirectional (v3.13 LOW fix): the gate used to
	// check only lexer -> editor, so a stale editor
	// keyword for a removed builtin passed forever.
	// Editor keyword lists are parsed out and must
	// equal the lexer set exactly, both ways.
	vimData, err := os.ReadFile("../../editors/vim/syntax/grass.vim")
	if err != nil {
		t.Fatalf("read vim syntax: %v", err)
	}
	vimWords := map[string]bool{}
	for _, line := range strings.Split(string(vimData), "\n") {
		fields := strings.Fields(line)
		if len(fields) >= 3 && fields[0] == "syntax" && fields[1] == "keyword" {
			for _, w := range fields[3:] {
				vimWords[w] = true
			}
		}
	}
	nanoData, err := os.ReadFile("../../editors/nano/grass.nanorc")
	if err != nil {
		t.Fatalf("read nano syntax: %v", err)
	}
	nanoWords := map[string]bool{}
	group := regexp.MustCompile(`\\b\(([a-zA-Z0-9_|]+)\)\\b`)
	for _, m := range group.FindAllStringSubmatch(string(nanoData), -1) {
		for _, w := range strings.Split(m[1], "|") {
			nanoWords[w] = true
		}
	}
	for path, words := range map[string]map[string]bool{
		"editors/vim/syntax/grass.vim": vimWords,
		"editors/nano/grass.nanorc":    nanoWords,
	} {
		if len(words) == 0 {
			t.Fatalf("%s: no editor keywords parsed; parser stale?", path)
		}
		for w := range lexerWords {
			if !words[w] {
				t.Errorf("%s missing lexer keyword %q", path, w)
			}
		}
		for w := range words {
			if !lexerWords[w] {
				t.Errorf("%s has stale keyword %q (not in lexer.rs)", path, w)
			}
		}
	}
}

// TestFmtAtomicWriteFailureStopsBatch — CP7 MEDIUM fix
// (v3.13): under RLIMIT_FSIZE the write fails; the
// original must stay byte-identical (the old in-place
// write truncated it to the limit), no temp litter may
// remain, and the batch stops instead of marching on
// to destroy the next file.
func TestFmtAtomicWriteFailureStopsBatch(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	var b strings.Builder
	b.WriteString("fn main() {\n")
	for i := 0; i < 400; i++ {
		b.WriteString("print(1)\n")
	}
	b.WriteString("}\n")
	big := writeFile(t, dir, "big.grass", b.String())
	small := writeFile(t, dir, "small.grass", "fn main() {\nprint(1)\n}\n")
	cmd := exec.Command("sh", "-c", `trap "" XFSZ; ulimit -f 1; exec "$@"`, "sh", bin, "fmt", big, small)
	var stdout, stderr strings.Builder
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	err := cmd.Run()
	code := 0
	if err != nil {
		if exitErr, ok := err.(*exec.ExitError); ok {
			code = exitErr.ExitCode()
		} else {
			t.Fatalf("run fmt under RLIMIT_FSIZE: %v", err)
		}
	}
	if code != 1 || !strings.Contains(stderr.String(), "stopping after the write failure") {
		t.Fatalf("code=%d stderr:\n%s", code, stderr.String())
	}
	got, err := os.ReadFile(big)
	if err != nil || string(got) != b.String() {
		t.Fatalf("big.grass not byte-identical after failed write (len %d, want %d)", len(got), b.Len())
	}
	got, err = os.ReadFile(small)
	if err != nil || string(got) != "fn main() {\nprint(1)\n}\n" {
		t.Fatalf("small.grass was processed after write failure: %q", got)
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatalf("read dir: %v", err)
	}
	for _, e := range entries {
		if strings.Contains(e.Name(), "grass-tmp") {
			t.Fatalf("temp litter left behind: %s", e.Name())
		}
	}
	// Mode is preserved across the atomic replace.
	locked := writeFile(t, dir, "mode.grass", "fn main() {\nprint(1)\n}\n")
	if err := os.Chmod(locked, 0o640); err != nil {
		t.Fatalf("chmod: %v", err)
	}
	code, _, stderr2 := runGrass(t, bin, nil, "fmt", locked)
	info, statErr := os.Stat(locked)
	if code != 0 || statErr != nil || info.Mode().Perm() != 0o640 {
		t.Fatalf("mode code=%d perm=%v err=%v stderr:\n%s", code, info.Mode().Perm(), statErr, stderr2)
	}
}

// TestFmtExpansionSymlinkDedup — CP7 LOW fixes (v3.13):
// a bad target no longer aborts the batch, dedup is by
// canonical path, a symlinked directory is refused for
// rewrite like a symlinked leaf, and --check advice
// names the real file.
func TestFmtExpansionSymlinkDedup(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	good := writeFile(t, dir, "good.grass", "fn main() {\nprint(1)\n}\n")
	code, _, stderr := runGrass(t, bin, nil, "fmt", filepath.Join(dir, "missing.grass"), good)
	got, _ := os.ReadFile(good)
	if code != 1 || string(got) != "fn main() {\n    print(1)\n}\n" || !strings.Contains(stderr, "missing.grass") {
		t.Fatalf("expansion-continue code=%d good=%q stderr:\n%s", code, got, stderr)
	}
	real := writeFile(t, dir, "real.grass", "fn main() {\nprint(2)\n}\n")
	link := filepath.Join(dir, "link.grass")
	if err := os.Symlink(real, link); err != nil {
		t.Fatalf("symlink: %v", err)
	}
	// Canonical dedup: link + real is one file, and the
	// real spelling wins, so the rewrite succeeds once.
	code, _, stderr = runGrass(t, bin, nil, "fmt", link, real)
	got, _ = os.ReadFile(real)
	if code != 0 || string(got) != "fn main() {\n    print(2)\n}\n" {
		t.Fatalf("dedup code=%d real=%q stderr:\n%s", code, got, stderr)
	}
	// --check advice names the real file, not the link.
	writeFile(t, dir, "real.grass", "fn main() {\nprint(2)\n}\n")
	code, _, stderr = runGrass(t, bin, nil, "fmt", "--check", link)
	if code != 1 || !strings.Contains(stderr, "run: grass fmt "+real) {
		t.Fatalf("check advice code=%d stderr:\n%s", code, stderr)
	}
	// Symlinked directory: rewrite refused, check reads.
	sub := filepath.Join(dir, "sub")
	if err := os.Mkdir(sub, 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	inner := writeFile(t, sub, "inner.grass", "fn main() {\nprint(3)\n}\n")
	dirLink := filepath.Join(dir, "sublink")
	if err := os.Symlink(sub, dirLink); err != nil {
		t.Fatalf("symlink dir: %v", err)
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", dirLink)
	got, _ = os.ReadFile(inner)
	if code != 1 || string(got) != "fn main() {\nprint(3)\n}\n" || !strings.Contains(stderr, "symlinked directory") {
		t.Fatalf("symlink dir code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", "--check", dirLink)
	if code != 1 || !strings.Contains(stderr, "is not formatted") {
		t.Fatalf("symlink dir check code=%d stderr:\n%s", code, stderr)
	}
	// Trailing slash must not bypass the symlinked-dir
	// refusal (Lstat("link/") follows the link), and a
	// file named through a symlinked parent is refused
	// like a symlinked leaf (v3.13.1 CP8 LOWs).
	code, _, stderr = runGrass(t, bin, nil, "fmt", dirLink+"/")
	got, _ = os.ReadFile(inner)
	if code != 1 || string(got) != "fn main() {\nprint(3)\n}\n" || !strings.Contains(stderr, "symlinked directory") {
		t.Fatalf("symlink dir slash code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", filepath.Join(dirLink, "inner.grass"))
	got, _ = os.ReadFile(inner)
	if code != 1 || string(got) != "fn main() {\nprint(3)\n}\n" || !strings.Contains(stderr, "passes through the symlink") {
		t.Fatalf("symlink parent code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	// A `..` after a symlink does not un-name it
	// (v3.14 FMT-DOTDOT-SYMLINK): lexical Clean used to
	// cancel sublink/.. before the component check, so
	// both the file form and the directory form wrote
	// through the link. Named components are judged as
	// written; --check still reads through.
	realDir := filepath.Join(dir, "real")
	if err := os.Mkdir(realDir, 0o755); err != nil {
		t.Fatalf("mkdir real: %v", err)
	}
	realInner := writeFile(t, realDir, "inner.grass", "fn main() {\nprint(5)\n}\n")
	dotdotFile := dirLink + "/../real/inner.grass"
	code, _, stderr = runGrass(t, bin, nil, "fmt", dotdotFile)
	got, _ = os.ReadFile(realInner)
	if code != 1 || string(got) != "fn main() {\nprint(5)\n}\n" || !strings.Contains(stderr, "passes through the symlink") {
		t.Fatalf("dotdot symlink file code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", dirLink+"/../real")
	got, _ = os.ReadFile(realInner)
	if code != 1 || string(got) != "fn main() {\nprint(5)\n}\n" || !strings.Contains(stderr, "symlinked directory") {
		t.Fatalf("dotdot symlink dir code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	code, _, stderr = runGrass(t, bin, nil, "fmt", "--check", dotdotFile)
	if code != 1 || !strings.Contains(stderr, "is not formatted") {
		t.Fatalf("dotdot symlink check code=%d stderr:\n%s", code, stderr)
	}
	// `..` with no symlink component is not banned:
	// the same shape through a real directory formats.
	code, _, stderr = runGrass(t, bin, nil, "fmt", sub+"/../real/inner.grass")
	got, _ = os.ReadFile(realInner)
	if code != 0 || string(got) != "fn main() {\n    print(5)\n}\n" {
		t.Fatalf("dotdot real code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	// Dedup prefers the spelling with no symlink
	// component, so parent-link + real formats once.
	code, _, stderr = runGrass(t, bin, nil, "fmt", filepath.Join(dirLink, "inner.grass"), inner)
	got, _ = os.ReadFile(inner)
	if code != 0 || string(got) != "fn main() {\n    print(3)\n}\n" {
		t.Fatalf("dedup parent code=%d inner=%q stderr:\n%s", code, got, stderr)
	}
	// Read-only stays read-only under the applicable
	// permission class: 0400 refuses, and 0466 (group/other
	// write, owner read-only — owner class wins for the
	// owner) refuses too (v3.13.1 CP8 LOW).
	ro := writeFile(t, dir, "ro.grass", "fn main() {\nprint(4)\n}\n")
	for _, mode := range []os.FileMode{0o400, 0o466} {
		if err := os.Chmod(ro, mode); err != nil {
			t.Fatalf("chmod %v: %v", mode, err)
		}
		code, _, stderr = runGrass(t, bin, nil, "fmt", ro)
		got, _ = os.ReadFile(ro)
		if code != 1 || string(got) != "fn main() {\nprint(4)\n}\n" || !strings.Contains(stderr, "read-only") {
			t.Fatalf("readonly %v code=%d ro=%q stderr:\n%s", mode, code, got, stderr)
		}
	}
	if err := os.Chmod(ro, 0o600); err != nil {
		t.Fatalf("chmod restore: %v", err)
	}
}

// TestFileWritableEffective — v3.13.1 CP8 LOW: the
// read-only check is the applicable permission class
// for this process, not the owner write bit alone.
func TestFileWritableEffective(t *testing.T) {
	dir := t.TempDir()
	path := writeFile(t, dir, "w.grass", "fn main() { print(1) }\n")
	for mode, want := range map[os.FileMode]bool{
		0o600: true,
		0o200: true,
		0o400: false,
		0o466: false, // owner class wins over group/other
		0o000: false,
	} {
		if err := os.Chmod(path, mode); err != nil {
			t.Fatalf("chmod %v: %v", mode, err)
		}
		if got := fileWritable(path); got != want {
			t.Fatalf("fileWritable mode %v = %v, want %v", mode, got, want)
		}
	}
	if err := os.Chmod(path, 0o600); err != nil {
		t.Fatalf("chmod restore: %v", err)
	}
	if fileWritable(filepath.Join(dir, "missing.grass")) {
		t.Fatalf("fileWritable(missing) = true, want false")
	}
}

// TestLockVerifyDrift — CP8 (v3.13): grass lock pins
// entry + transitive imports by sha256 in grass.lock;
// grass verify is read-only and reports changed /
// added / removed drift with exit 1.
func TestLockVerifyDrift(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	env := []string{"GRASS_GRASSC=" + grassc}
	if err := os.Mkdir(filepath.Join(dir, "lib"), 0o755); err != nil {
		t.Fatalf("mkdir: %v", err)
	}
	writeFile(t, filepath.Join(dir, "lib"), "math.grass", "fn double(x) => x * 2\n")
	main := writeFile(t, dir, "main.grass",
		"import \"lib/math.grass\"\nfn main() { print(double(21)) }\n")
	// Verify before lock: loud, names the fix.
	code, _, stderr := runGrass(t, bin, env, "verify", main)
	if code != 1 || !strings.Contains(stderr, "grass lock") {
		t.Fatalf("verify-no-lock code=%d stderr:\n%s", code, stderr)
	}
	code, stdout, stderr := runGrass(t, bin, env, "lock", main)
	if code != 0 || !strings.Contains(stdout, "2 files pinned") {
		t.Fatalf("lock code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	lockRaw, err := os.ReadFile(filepath.Join(dir, "grass.lock"))
	if err != nil || !strings.Contains(string(lockRaw), `"path": "lib/math.grass"`) ||
		!strings.Contains(string(lockRaw), `"entry": "main.grass"`) {
		t.Fatalf("lockfile err=%v:\n%s", err, lockRaw)
	}
	code, stdout, stderr = runGrass(t, bin, env, "verify", main)
	if code != 0 || !strings.Contains(stdout, "matches grass.lock (2 files)") {
		t.Fatalf("verify code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	// Changed import drifts; verify writes nothing.
	writeFile(t, filepath.Join(dir, "lib"), "math.grass", "fn double(x) => x * 3\n")
	code, _, stderr = runGrass(t, bin, env, "verify", main)
	after, _ := os.ReadFile(filepath.Join(dir, "grass.lock"))
	if code != 1 || !strings.Contains(stderr, "changed lib/math.grass") ||
		string(after) != string(lockRaw) {
		t.Fatalf("changed code=%d stderr:\n%s", code, stderr)
	}
	// Added import drifts as added (and entry changed).
	writeFile(t, filepath.Join(dir, "lib"), "extra.grass", "fn triple(x) => x * 3\n")
	writeFile(t, dir, "main.grass",
		"import \"lib/math.grass\"\nimport \"lib/extra.grass\"\nfn main() { print(double(21) + triple(1)) }\n")
	code, _, stderr = runGrass(t, bin, env, "verify", main)
	if code != 1 || !strings.Contains(stderr, "added   lib/extra.grass") {
		t.Fatalf("added code=%d stderr:\n%s", code, stderr)
	}
	// Re-lock, then drop the import: removed drift.
	code, _, stderr = runGrass(t, bin, env, "lock", main)
	if code != 0 {
		t.Fatalf("re-lock code=%d stderr:\n%s", code, stderr)
	}
	writeFile(t, dir, "main.grass", "fn main() { print(42) }\n")
	code, _, stderr = runGrass(t, bin, env, "verify", main)
	if code != 1 || !strings.Contains(stderr, "removed lib/math.grass") ||
		!strings.Contains(stderr, "removed lib/extra.grass") {
		t.Fatalf("removed code=%d stderr:\n%s", code, stderr)
	}
	// Trailing garbage after the JSON value is
	// malformed, not a pass (v3.13.1 CP8 LOW: Decode
	// alone never looked past the first value).
	current, err := os.ReadFile(filepath.Join(dir, "grass.lock"))
	if err != nil {
		t.Fatalf("read lock: %v", err)
	}
	writeFile(t, dir, "grass.lock", string(current)+"garbage\n")
	code, _, stderr = runGrass(t, bin, env, "verify", main)
	if code != 1 || !strings.Contains(stderr, "not a valid lockfile") {
		t.Fatalf("trailing garbage code=%d stderr:\n%s", code, stderr)
	}
	writeFile(t, dir, "grass.lock", string(current)+"{}\n")
	code, _, stderr = runGrass(t, bin, env, "verify", main)
	if code != 1 || !strings.Contains(stderr, "not a valid lockfile") {
		t.Fatalf("second value code=%d stderr:\n%s", code, stderr)
	}
	// Malformed lockfile is a clean error, not a pass.
	writeFile(t, dir, "grass.lock", "{nope\n")
	code, _, stderr = runGrass(t, bin, env, "verify", main)
	if code != 1 || !strings.Contains(stderr, "not a valid lockfile") {
		t.Fatalf("malformed code=%d stderr:\n%s", code, stderr)
	}
	code, _, _ = runGrass(t, bin, env, "lock")
	if code != 2 {
		t.Fatalf("lock usage code=%d, want 2", code)
	}
}

// TestBuildWasmTarget (v3.20): --target wasm32 produces a .wasm
// module (default name stem.wasm in the working directory, or the
// -o path), in either flag spelling and either position. The
// module bytes are checked here; executing them under Node is
// the Rust suite's wasm_core_executes_in_node.
func TestBuildWasmTarget(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	env := []string{"GRASS_GRASSC=" + grassc}
	src := writeFile(t, work, "fib.grass",
		"fn fib(n) => if n < 2 { n } else { fib(n - 1) + fib(n - 2) }\n"+
			"fn main() {\n    print(fib(10))\n    print(concat(\"grass\", \"-wasm\"))\n}\n")
	// Default output: run in work so stem.wasm lands there.
	cmd := exec.Command(grass, "build", "--target", "wasm32", src)
	cmd.Dir = work
	cmd.Env = append(os.Environ(), env...)
	out, err := cmd.CombinedOutput()
	if err != nil {
		t.Fatalf("build --target wasm32: %v\n%s", err, out)
	}
	if !strings.Contains(string(out), "Built fib.wasm") {
		t.Fatalf("expected 'Built fib.wasm', got: %s", out)
	}
	data, err := os.ReadFile(filepath.Join(work, "fib.wasm"))
	if err != nil {
		t.Fatalf("read fib.wasm: %v", err)
	}
	if len(data) < 8 || string(data[:4]) != "\x00asm" || data[4] != 1 {
		t.Fatalf("fib.wasm is not a wasm module: % x", data[:min(8, len(data))])
	}
	// Explicit -o with the --target= spelling, flag after input.
	explicit := filepath.Join(work, "custom.bin")
	code, stdout, stderr := runGrass(t, grass, env,
		"build", src, "--target=wasm32", "-o", explicit)
	if code != 0 || !strings.Contains(stdout, "Built "+explicit) {
		t.Fatalf("explicit wasm build code=%d stdout=%q stderr=%q", code, stdout, stderr)
	}
	data, err = os.ReadFile(explicit)
	if err != nil || len(data) < 4 || string(data[:4]) != "\x00asm" {
		t.Fatalf("custom.bin is not a wasm module: %v", err)
	}
	// No temp litter from the temp+rename write.
	if left := tempLeftovers(t, work, ".custom.bin.grassc-"); len(left) != 0 {
		t.Fatalf("wasm temp file leaked: %v", left)
	}
}

// TestBuildWasmRejects (v3.20, parity v3.29): an unknown
// target, --target on run/check, and a program past the
// wasm parameter-pair limit all fail clearly; the limit
// rejection names it and leaves a pre-existing output
// byte-identical. Arrays compile (full parity).
func TestBuildWasmRejects(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	env := []string{"GRASS_GRASSC=" + grassc}
	hello := writeFile(t, work, "hello.grass", helloSource)
	code, _, stderr := runGrass(t, grass, env, "build", "--target", "wasm64", hello)
	if code != 2 || !strings.Contains(stderr, "--target must be native or wasm32") {
		t.Fatalf("unknown target code=%d stderr=%q", code, stderr)
	}
	code, _, stderr = runGrass(t, grass, env, "build", "--target", "wasm32", "--target", "native", hello)
	if code != 2 || !strings.Contains(stderr, "--target given twice") {
		t.Fatalf("duplicate target code=%d stderr=%q", code, stderr)
	}
	for _, command := range []string{"run", "check"} {
		code, _, stderr = runGrass(t, grass, env, command, "--target", "wasm32", hello)
		if code != 2 || !strings.Contains(stderr, "does not take --target") {
			t.Fatalf("%s --target code=%d stderr=%q", command, code, stderr)
		}
	}
	arrays := writeFile(t, work, "arrays.grass",
		"fn main() {\n    a := [1, 2, 3]\n    print(a[0])\n}\n")
	code, _, stderr = runGrass(t, grass, env,
		"build", "--target", "wasm32", arrays, "-o", filepath.Join(work, "arrays.wasm"))
	if code != 0 {
		t.Fatalf("array program must compile (full parity) code=%d stderr=%q", code, stderr)
	}
	params := make([]string, 501)
	for i := range params {
		params[i] = "p" + strconv.Itoa(i)
	}
	wide := writeFile(t, work, "wide.grass",
		"fn wide("+strings.Join(params, ", ")+") => 1\nfn main() { print(1) }\n")
	out := writeFile(t, work, "wide.wasm", "previous bytes")
	code, _, stderr = runGrass(t, grass, env,
		"build", "--target", "wasm32", wide, "-o", out)
	if code != 1 || !strings.Contains(stderr, "501 parameters") {
		t.Fatalf("wide program code=%d stderr=%q", code, stderr)
	}
	if !strings.Contains(stderr, "wide.grass:1:") {
		t.Fatalf("diagnostic must point at the function: %q", stderr)
	}
	data, err := os.ReadFile(out)
	if err != nil || string(data) != "previous bytes" {
		t.Fatalf("rejected build touched the existing output: %q %v", data, err)
	}
}
