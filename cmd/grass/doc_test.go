// Tests for the doc generator (v3.25): real binary + real
// grassc deps closure, stdout and -o modes, symlink refusal,
// and clean errors. Nothing documented is executed.
package main

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func docFixture(t *testing.T, work string) string {
	t.Helper()
	writeFile(t, work, "math.grass",
		"# Doubles a number.\n# Pure.\nfn double(x) => x * 2\n\nfn helper(a, b) => a + b\n")
	return writeFile(t, work, "main.grass",
		"# Entry docs.\nimport \"math.grass\" as math\n\n# Greets |loudly|.\nfn greet(name) => concat(\"hi \", name)\n\nfn main() {\n    print(math.double(21))\n}\n")
}

// TestDocStdout: entry + transitive imports documented in deps
// order, aliased import named, doc comments attached, markdown
// in comments escaped, main marked as entry point.
func TestDocStdout(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	entry := docFixture(t, work)
	code, stdout, stderr := runGrass(t, grass,
		[]string{"GRASS_GRASSC=" + grassc}, "doc", entry)
	if code != 0 || stderr != "" {
		t.Fatalf("code=%d stderr=%q stdout=%q", code, stderr, stdout)
	}
	for _, want := range []string{
		"# main.grass\n", "## `main.grass`", "## `math.grass`",
		"- `math.grass` as `math`",
		"### `greet`", "`fn greet(name)`", `Greets \|loudly\|.`,
		"### `main`", "Entry point.",
		"### `double`", "`fn double(x)`", "Doubles a number.",
		"### `helper`", "`fn helper(a, b)`",
	} {
		if !strings.Contains(stdout, want) {
			t.Fatalf("doc missing %q:\n%s", want, stdout)
		}
	}
	if strings.Index(stdout, "## `main.grass`") > strings.Index(stdout, "## `math.grass`") {
		t.Fatalf("entry must come first:\n%s", stdout)
	}
}

// TestDocOutputFile: -o writes atomically with the same content
// as stdout, preserves mode, and refuses a symlink leaf.
func TestDocOutputFile(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	entry := docFixture(t, work)
	env := []string{"GRASS_GRASSC=" + grassc}
	_, stdout, _ := runGrass(t, grass, env, "doc", entry)

	out := filepath.Join(work, "API.md")
	if err := os.WriteFile(out, []byte("old\n"), 0o640); err != nil {
		t.Fatal(err)
	}
	code, _, stderr := runGrass(t, grass, env, "doc", entry, "-o", out)
	if code != 0 {
		t.Fatalf("code=%d stderr=%q", code, stderr)
	}
	data, err := os.ReadFile(out)
	if err != nil || string(data) != stdout {
		t.Fatalf("-o content differs from stdout: err=%v", err)
	}
	if info, _ := os.Stat(out); info.Mode().Perm() != 0o640 {
		t.Fatalf("mode = %v, want 0640 preserved", info.Mode().Perm())
	}
	link := filepath.Join(work, "link.md")
	if err := os.Symlink(out, link); err != nil {
		t.Fatal(err)
	}
	code, _, stderr = runGrass(t, grass, env, "doc", entry, "-o", link)
	if code != 1 || !strings.Contains(stderr, "symlink") {
		t.Fatalf("symlink: code=%d stderr=%q", code, stderr)
	}
}

// TestDocErrors: usage, missing file and syntax error are clean
// failures; a detached comment is not attached to a function.
func TestDocErrors(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	env := []string{"GRASS_GRASSC=" + grassc}
	if code, _, stderr := runGrass(t, grass, env, "doc"); code != 2 ||
		!strings.Contains(stderr, "usage: grass doc") {
		t.Fatalf("usage: code=%d stderr=%q", code, stderr)
	}
	if code, _, _ := runGrass(t, grass, env, "doc",
		filepath.Join(work, "nope.grass")); code != 1 {
		t.Fatalf("missing: code=%d, want 1", code)
	}
	bad := writeFile(t, work, "bad.grass", "fn main() { print(\"x) }\n")
	if code, stdout, _ := runGrass(t, grass, env, "doc", bad); code != 1 || stdout != "" {
		t.Fatalf("syntax: code=%d stdout=%q, want 1 and no doc", code, stdout)
	}
	f := parseDocFile("x.grass", "# detached\n\nfn f() => 1\n# attached\nfn g() => 2\n")
	if len(f.fns) != 2 || len(f.fns[0].doc) != 0 ||
		len(f.fns[1].doc) != 1 || f.fns[1].doc[0] != "attached" {
		t.Fatalf("doc attachment wrong: %+v", f.fns)
	}
}
