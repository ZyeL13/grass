package main

// Local-first package registry (v3.19, §81):
// grass add/list over a local registry.json index,
// exact name@version pins in grass.lock v2, import by
// name resolved by grassc only through the pin, hash
// verified before merge, no network path.

import (
	"bufio"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
)

func sha256Hex(s string) string {
	sum := sha256.Sum256([]byte(s))
	return hex.EncodeToString(sum[:])
}

// writeRegistry creates dir/registry with the given
// name@version -> source packages and a correct index.
func writeRegistry(t *testing.T, dir string, pkgs map[string]string) string {
	t.Helper()
	reg := filepath.Join(dir, "registry")
	var entries []string
	for key, src := range pkgs {
		name, version, _ := strings.Cut(key, "@")
		rel := name + "-" + version + "/" + name + ".grass"
		if err := os.MkdirAll(filepath.Join(reg, name+"-"+version), 0o755); err != nil {
			t.Fatalf("mkdir registry: %v", err)
		}
		writeFile(t, filepath.Join(reg, name+"-"+version), name+".grass", src)
		entries = append(entries, fmt.Sprintf(
			`{"name":%q,"version":%q,"path":%q,"sha256":%q}`,
			name, version, rel, sha256Hex(src)))
	}
	if err := os.MkdirAll(reg, 0o755); err != nil {
		t.Fatalf("mkdir registry: %v", err)
	}
	writeFile(t, reg, "registry.json",
		`{"version":1,"packages":[`+strings.Join(entries, ",")+"]}\n")
	return reg
}

func runGrassInDir(t *testing.T, bin, dir string, extraEnv []string, args ...string) (int, string, string) {
	t.Helper()
	cmd := exec.Command(bin, args...)
	cmd.Dir = dir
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

// TestRegistryAddListImportByName — the whole loop:
// list the local index, add pins name@version+sha256
// in grass.lock v2, import "math" runs, grass lock
// preserves the pin while refreshing file hashes,
// verify passes, and tampered package bytes fail the
// compile against the pin instead of running.
func TestRegistryAddListImportByName(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	grassc := findGrasscForTest(t)
	env := []string{"GRASS_GRASSC=" + grassc}
	reg := writeRegistry(t, dir, map[string]string{
		"math@1.0.0": "# math package\nfn double(x) => x * 2\n",
		"text@0.2.0": "fn shout(s) => concat(s, \"!\")\n",
	})
	app := filepath.Join(dir, "app")
	if err := os.MkdirAll(app, 0o755); err != nil {
		t.Fatalf("mkdir app: %v", err)
	}
	main := writeFile(t, app, "main.grass",
		"import \"math\"\nfn main() { print(double(21)) }\n")

	code, stdout, stderr := runGrass(t, bin, env, "list", "--registry", reg)
	if code != 0 || !strings.Contains(stdout, "math@1.0.0  math-1.0.0/math.grass\n") ||
		!strings.Contains(stdout, "text@0.2.0  text-0.2.0/text.grass\n") ||
		strings.Index(stdout, "math@") > strings.Index(stdout, "text@") {
		t.Fatalf("list code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	// Unpinned import fails before add, naming the fix.
	code, _, stderr = runGrass(t, bin, env, "run", main)
	if code != 1 || !strings.Contains(stderr, "not pinned") ||
		!strings.Contains(stderr, "grass add math@") {
		t.Fatalf("unpinned run code=%d stderr:\n%s", code, stderr)
	}
	code, stdout, stderr = runGrass(t, bin, env,
		"add", "--registry", reg, "math@1.0.0", main)
	if code != 0 || !strings.Contains(stdout, "Added math@1.0.0 (pinned in ") {
		t.Fatalf("add code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	lockRaw, err := os.ReadFile(filepath.Join(app, "grass.lock"))
	if err != nil || !strings.Contains(string(lockRaw), `"version": 2`) ||
		!strings.Contains(string(lockRaw), `"name": "math"`) ||
		!strings.Contains(string(lockRaw), `"path": "../registry/math-1.0.0/math.grass"`) {
		t.Fatalf("lock err=%v:\n%s", err, lockRaw)
	}
	code, stdout, stderr = runGrass(t, bin, env, "run", main)
	if code != 0 || stdout != "42\n" {
		t.Fatalf("run code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	// grass lock refreshes file pins, keeps packages.
	code, _, stderr = runGrass(t, bin, env, "lock", main)
	if code != 0 {
		t.Fatalf("lock code=%d stderr:\n%s", code, stderr)
	}
	lockRaw, _ = os.ReadFile(filepath.Join(app, "grass.lock"))
	if !strings.Contains(string(lockRaw), `"packages"`) ||
		!strings.Contains(string(lockRaw), `"path": "main.grass"`) {
		t.Fatalf("lock dropped pins:\n%s", lockRaw)
	}
	code, stdout, stderr = runGrass(t, bin, env, "verify", main)
	if code != 0 || !strings.Contains(stdout, "matches grass.lock (2 files)") {
		t.Fatalf("verify code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	// Tampered package content must not run.
	writeFile(t, filepath.Join(reg, "math-1.0.0"), "math.grass",
		"fn double(x) => x * 3\n")
	code, stdout, stderr = runGrass(t, bin, env, "run", main)
	if code != 1 || stdout != "" ||
		!strings.Contains(stderr, "does not match its grass.lock pin") {
		t.Fatalf("tamper run code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	code, _, _ = runGrass(t, bin, env, "verify", main)
	if code != 1 {
		t.Fatalf("tamper verify code=%d, want 1", code)
	}
}

// TestRegistryRejectsNetworkAndBadIndex — no fetch by
// flag or by URL, exact versions only, and a hostile
// or sloppy index (escaping path, wrong hash,
// duplicate) pins nothing.
func TestRegistryRejectsNetworkAndBadIndex(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	reg := writeRegistry(t, dir, map[string]string{
		"math@1.0.0": "fn double(x) => x * 2\n",
	})
	cases := []struct {
		args []string
		want string
	}{
		{[]string{"add", "--fetch", "math@1.0.0"}, "never fetches"},
		{[]string{"list", "--registry", "https://example.com/registry"}, "local only"},
		{[]string{"add", "--registry", reg, "math"}, "exact version"},
		{[]string{"add", "--registry", reg, "math@^1.0.0"}, "exact version"},
		{[]string{"add", "--registry", reg, "math@latest"}, "exact version"},
		{[]string{"add", "--registry", reg, "math@9.9.9"}, "not in the local registry"},
		{[]string{"add", "--registry", reg, "../math@1.0.0"}, "exact version"},
	}
	for _, tc := range cases {
		code, _, stderr := runGrass(t, bin, env, tc.args...)
		if code == 0 || !strings.Contains(stderr, tc.want) {
			t.Errorf("%v code=%d stderr:\n%s", tc.args, code, stderr)
		}
	}
	// Index path escaping the registry is rejected.
	writeFile(t, reg, "registry.json",
		`{"version":1,"packages":[{"name":"math","version":"1.0.0","path":"../outside.grass","sha256":"`+
			sha256Hex("fn double(x) => x * 2\n")+`"}]}`+"\n")
	code, _, stderr := runGrass(t, bin, env, "list", "--registry", reg)
	if code != 1 || !strings.Contains(stderr, "escapes the registry") {
		t.Fatalf("escape list code=%d stderr:\n%s", code, stderr)
	}
	// Index hash that does not match the file pins nothing.
	writeFile(t, reg, "registry.json",
		`{"version":1,"packages":[{"name":"math","version":"1.0.0","path":"math-1.0.0/math.grass","sha256":"`+
			sha256Hex("something else")+`"}]}`+"\n")
	code, _, stderr = runGrass(t, bin, env, "add", "--registry", reg, "math@1.0.0")
	if code != 1 || !strings.Contains(stderr, "does not match the registry index sha256") {
		t.Fatalf("hash add code=%d stderr:\n%s", code, stderr)
	}
	// Duplicate name@version in the index is rejected.
	entry := `{"name":"math","version":"1.0.0","path":"math-1.0.0/math.grass","sha256":"` +
		sha256Hex("fn double(x) => x * 2\n") + `"}`
	writeFile(t, reg, "registry.json",
		`{"version":1,"packages":[`+entry+`,`+entry+"]}\n")
	code, _, stderr = runGrass(t, bin, env, "list", "--registry", reg)
	if code != 1 || !strings.Contains(stderr, "twice") {
		t.Fatalf("dup list code=%d stderr:\n%s", code, stderr)
	}
}

// TestRegistryAddDefaultLockAndReplace — add without
// an entry pins into ./grass.lock, a program in a
// subdirectory resolves through that ancestor lock,
// re-adding a name replaces its one pinned version,
// and an import naming the old version fails clearly.
func TestRegistryAddDefaultLockAndReplace(t *testing.T) {
	dir := t.TempDir()
	bin := buildGrass(t, dir)
	env := []string{"GRASS_GRASSC=" + findGrasscForTest(t)}
	reg := writeRegistry(t, dir, map[string]string{
		"math@1.0.0": "fn double(x) => x * 2\n",
		"math@2.0.0": "fn double(x) => x * 2 + 1\n",
	})
	app := filepath.Join(dir, "app")
	sub := filepath.Join(app, "sub")
	if err := os.MkdirAll(sub, 0o755); err != nil {
		t.Fatalf("mkdir sub: %v", err)
	}
	main := writeFile(t, sub, "main.grass",
		"import \"math\"\nfn main() { print(double(21)) }\n")
	// Relative --registry: the pin path must still be
	// stored relative to the lock directory, not as
	// the registry path as typed.
	code, stdout, stderr := runGrassInDir(t, bin, app, env,
		"add", "--registry", "../registry", "math@1.0.0")
	if code != 0 || !strings.Contains(stdout, "Added math@1.0.0") {
		t.Fatalf("add code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	code, stdout, stderr = runGrass(t, bin, env, "run", main)
	if code != 0 || stdout != "42\n" {
		t.Fatalf("ancestor run code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	code, stdout, stderr = runGrassInDir(t, bin, app, env,
		"add", "--registry", reg, "math@2.0.0")
	if code != 0 || !strings.Contains(stdout, "replaced math@1.0.0") {
		t.Fatalf("replace code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	lockRaw, _ := os.ReadFile(filepath.Join(app, "grass.lock"))
	if strings.Count(string(lockRaw), `"name": "math"`) != 1 ||
		!strings.Contains(string(lockRaw), `"version": "2.0.0"`) {
		t.Fatalf("replace lock:\n%s", lockRaw)
	}
	code, stdout, stderr = runGrass(t, bin, env, "run", main)
	if code != 0 || stdout != "43\n" {
		t.Fatalf("v2 run code=%d stdout=%q stderr:\n%s", code, stdout, stderr)
	}
	writeFile(t, sub, "main.grass",
		"import \"math@1.0.0\"\nfn main() { print(double(21)) }\n")
	code, _, stderr = runGrass(t, bin, env, "run", main)
	if code != 1 || !strings.Contains(stderr, "pins math@2.0.0") {
		t.Fatalf("version mismatch code=%d stderr:\n%s", code, stderr)
	}
}

// TestDuplicateJSONKeysRefused (v3.25.1 LOW): every JSON file
// the CLI trusts — grass.lock, the registry index, the test
// cache — refuses duplicate object keys at any level instead
// of silently keeping the last, matching grassc's strict
// lock reader and the contract preview scan. An LSP message
// with a duplicate key is a parse error, never last-wins.
func TestDuplicateJSONKeysRefused(t *testing.T) {
	work := t.TempDir()
	lock := writeFile(t, work, "grass.lock",
		`{"version":1,"version":2,"entry":"main.grass","files":[]}`+"\n")
	if _, err := parseLockFile(lock); err == nil ||
		!strings.Contains(err.Error(), "duplicate") {
		t.Fatalf("lock duplicate key: err=%v", err)
	}
	reg := filepath.Join(work, "registry")
	if err := os.MkdirAll(reg, 0o755); err != nil {
		t.Fatal(err)
	}
	writeFile(t, reg, "registry.json",
		`{"version":1,"packages":[{"name":"math","name":"evil","version":"1.0.0","path":"math.grass","sha256":"`+
			strings.Repeat("0", 64)+`"}]}`+"\n")
	if _, _, err := loadRegistry(reg); err == nil ||
		!strings.Contains(err.Error(), "duplicate") {
		t.Fatalf("registry duplicate key: err=%v", err)
	}
	cache := writeFile(t, work, ".grass-test-cache.json",
		`{"version":1,"grass":"`+version+`","tests":{"a.grass":"`+
			strings.Repeat("0", 64)+`","a.grass":"`+strings.Repeat("1", 64)+`"}}`+"\n")
	if got := loadTestCache(cache); len(got) != 0 {
		t.Fatalf("cache duplicate key accepted: %v", got)
	}
	var out strings.Builder
	s := &lspServer{out: bufio.NewWriter(&out), docs: map[string]*lspDocument{}}
	s.handle([]byte(`{"jsonrpc":"2.0","id":1,"id":2,"method":"initialize","params":{}}`))
	if !strings.Contains(out.String(), "parse error") {
		t.Fatalf("lsp duplicate key: out=%q, want parse error", out.String())
	}
	// Case variants (v3.25.2 LOW): Go's struct decoder
	// matches fields case-insensitively, so "Version" and
	// "version" are one field read last-wins — a duplicate
	// in every way that matters at a trust boundary.
	for _, raw := range []string{
		`{"version":1,"Version":2,"entry":"main.grass","files":[]}`,
		`{"VERSION":1,"version":2,"entry":"main.grass","files":[]}`,
		`{"version":1,"entry":"main.grass","files":[{"path":"a.grass","Path":"b.grass","sha256":"` +
			strings.Repeat("0", 64) + `","bytes":1}]}`,
	} {
		if err := checkDuplicateJSONKeys([]byte(raw)); err == nil ||
			!strings.Contains(err.Error(), "duplicate") {
			t.Fatalf("case-variant duplicate accepted: %s (err=%v)", raw, err)
		}
	}
	lock2 := writeFile(t, work, "grass2.lock",
		`{"version":1,"Version":2,"entry":"main.grass","files":[]}`+"\n")
	if _, err := parseLockFile(lock2); err == nil ||
		!strings.Contains(err.Error(), "duplicate") {
		t.Fatalf("lock case-variant duplicate key: err=%v", err)
	}
	// The contract preview scan is the same class.
	if err := scanContractJSON([]byte(
		`{"chain_id":56,"Chain_Id":1,"to":"0x0000000000000000000000000000000000000001","value_wei":"0"}`)); err == nil ||
		!strings.Contains(err.Error(), "duplicate") {
		t.Fatalf("contract case-variant duplicate field: err=%v", err)
	}
}
