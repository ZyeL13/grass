// Command grass is the Grass toolchain CLI.
//
// It owns everything the programmer touches: parsing the command line,
// finding the compiler, rendering diagnostics in plain language, and
// running the program that was built. It owns NO language intelligence —
// there is no parser here. All of that lives in `grassc` (Rust), which
// this CLI invokes as a subprocess. If you are looking for how Grass
// code is understood, look in compiler/, not here.
package main

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sort"
	"strings"
	"syscall"
	"time"
)

const version = "3.12.0"

// diagnostic is one error as grassc reports it in JSON.
type diagnostic struct {
	File     string `json:"file"`
	Line     int    `json:"line"`
	Column   int    `json:"column"`
	Severity string `json:"severity"`
	Message  string `json:"message"`
}

type diagnosticsDoc struct {
	Diagnostics []diagnostic `json:"diagnostics"`
	Decisions   []decision   `json:"decisions"`
}

// decision is one ownership trade-off grassc met. Since v2.0.0
// (reference counting) there are none: the field stays in the JSON
// shape, always empty, so older tooling keeps parsing.
type decision struct {
	Kind   string  `json:"kind"`
	Line   int     `json:"line"`
	Column int     `json:"column"`
	Chosen *string `json:"chosen"`
	Source string  `json:"source"`
}

// usage is the welcome/identity surface: wordmark frame, then
// commands, then the grammar sketch. Lines stay short enough
// for a 360px Termux screen. Plain when piped (theme disabled);
// exit codes are the caller's, unchanged.
func usage() string { return usageFor(theme{}) }

func usageFor(t theme) string {
	return t.identity() + `
` + t.sage("Usage:") + `
  grass run <file.grass>
      compile and run the program
  grass build <file.grass> [-o out]
      compile to a native executable
  grass check <file.grass>
      check only; leave no binary behind
  grass fmt [--check] <file-or-dir>...
      format .grass files in place
      (dir: non-recursive; '-' = stdin)
  grass test [file-or-dir]
      run *_test.grass (default: .)
  grass version
      versions and environment

Ownership is reference counting
(v2.0.0): arrays and maps are shared,
writes alias, and the last reference
frees. --interactive / --strict and
grass.policy are accepted for
compatibility but inert: there is no
ownership trade-off left to decide.

` + t.sage("Grammar sketch (full grammar in README):") + `
  fn square(x) => x * x  # a function
  fn main() {
      x := 40 + 2       # mutable
      let y = 7         # immutable
      print(square(x))
      if x >= 42 {
          print("yes")
      } else {
          print("no")
      }
      s := if x == 42 { "ok" } else { "meh" }
      a := [5, 2, 8]    # array
      print(a[0] + len(a))
      m := {"ana": 10}  # map
      m["budi"] = 7     # insert/update
      while x > 0 { x = x - 1 }
  }
`
}

// findGrassc locates the Rust compiler binary. Lookup order (first hit wins):
//
//  1. $GRASS_GRASSC, if set — the escape hatch for a custom build.
//  2. Next to the grass binary itself (the installed layout: both live
//     in $PREFIX/bin on Termux, or side by side in a build directory).
//  3. Anywhere on PATH.
//  4. ../compiler/target/release/grassc relative to the grass binary —
//     the layout of a fresh checkout after `cargo build --release`.
//  5. ./grassc in the current directory.
//
// The order matters: an installed pair must win over a stale checkout.
func findGrassc() (string, error) {
	if p := os.Getenv("GRASS_GRASSC"); p != "" {
		// Audit SEC9-7: a directory (or non-executable file)
		// must error here, not as a fork/exec failure later.
		info, err := os.Stat(p)
		if err != nil {
			return "", fmt.Errorf("GRASS_GRASSC is set to %q but that file does not exist", p)
		}
		if !info.Mode().IsRegular() {
			return "", fmt.Errorf("GRASS_GRASSC is set to %q but that is not a regular file", p)
		}
		if info.Mode()&0o111 == 0 {
			return "", fmt.Errorf("GRASS_GRASSC is set to %q but that file is not executable", p)
		}
		return p, nil
	}
	// Steps 2–5, in the documented order. The code used to check the
	// checkout's release (and debug) build before PATH, so a stale
	// checkout grassc shadowed the installed one — the exact thing the
	// documented order exists to prevent (audit F3). The undocumented
	// debug fallback is gone with it: a debug build is a dev artifact
	// and must never silently shadow an installed compiler; anyone who
	// really wants it can point $GRASS_GRASSC at it.
	exe, err := os.Executable()
	var exeDir string
	if err == nil {
		exeDir = filepath.Dir(exe)
		if abs, err := filepath.Abs(filepath.Join(exeDir, "grassc")); err == nil {
			if _, err := os.Stat(abs); err == nil {
				return abs, nil
			}
		}
	}
	if p, err := exec.LookPath("grassc"); err == nil {
		return p, nil
	}
	if exeDir != "" {
		if abs, err := filepath.Abs(filepath.Join(exeDir, "..", "compiler", "target", "release", "grassc")); err == nil {
			if _, err := os.Stat(abs); err == nil {
				return abs, nil
			}
		}
	}
	if _, err := os.Stat("grassc"); err == nil {
		if abs, err := filepath.Abs("grassc"); err == nil {
			return abs, nil
		}
	}
	return "", fmt.Errorf("could not find 'grassc' (the Grass compiler).\n" +
		"Build it first: cd compiler && cargo build --release\n" +
		"Then put grassc next to the grass binary, or on your PATH.")
}

// runGrassc runs grassc and returns diagnostics on failure (nil on
// success) plus any ownership decisions it met (always empty since
// v2.0.0; kept for the JSON shape).
func runGrassc(input, output, mode, policyPath string) ([]diagnostic, []decision) {
	grassc, err := findGrassc()
	if err != nil {
		return []diagnostic{{File: input, Message: err.Error()}}, nil
	}
	args := []string{"compile", input, "-o", output, "--diagnostics-json", "--mode", mode}
	// Lstat, not Stat: a dangling grass.policy symlink must reach
	// grassc and error there, not silently mean "no policy"
	// (audit SA7-8).
	if _, err := os.Lstat(policyPath); err == nil {
		args = append(args, "--policy", policyPath)
	}
	cmd := exec.Command(grassc, args...)
	// JSON diagnostics come on stdout; anything else (linker chatter,
	// crashes) comes on stderr. Keep them apart so JSON stays parseable.
	var stdout, stderr strings.Builder
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := cmd.Run(); err != nil {
		// Non-zero exit: try the JSON first — that is the designed path.
		var doc diagnosticsDoc
		if jerr := json.Unmarshal([]byte(stdout.String()), &doc); jerr == nil && len(doc.Diagnostics) > 0 {
			return doc.Diagnostics, doc.Decisions
		}
		// Fallback: the compiler printed something we could not parse.
		// Show it raw rather than hiding it behind a generic message.
		msg := strings.TrimSpace(stdout.String() + "\n" + stderr.String())
		if msg == "" {
			msg = fmt.Sprintf("grassc failed with no message (exit: %v)", err)
		}
		return []diagnostic{{File: input, Message: msg}}, nil
	}
	var doc diagnosticsDoc
	_ = json.Unmarshal([]byte(stdout.String()), &doc)
	return nil, doc.Decisions
}

// parseModeFlags extracts --interactive / --strict from args.
func parseModeFlags(args []string) ([]string, string, bool) {
	mode := "auto"
	var rest []string
	for _, arg := range args {
		switch arg {
		case "--interactive":
			mode = "interactive"
		case "--strict":
			mode = "strict"
		default:
			rest = append(rest, arg)
		}
	}
	return rest, mode, true
}

// readBoundedRegular reads a whole file bounded (v3.8.1):
// non-blocking open, fstat regular-file check, cap+1 read.
// A FIFO or /dev/zero symlink is a clean error, never a
// hang or unbounded read, in fmt and diagnostic snippets
// alike (the compiler loader has the same shape).
func readBoundedRegular(path string, cap int64) ([]byte, error) {
	f, err := openNonblock(path)
	if err != nil {
		return nil, err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil {
		return nil, err
	}
	if !info.Mode().IsRegular() {
		return nil, fmt.Errorf("%s is not a regular file (refusing to read a device, pipe or directory as source)", path)
	}
	if info.Size() > cap {
		return nil, fmt.Errorf("%s is too large: %d bytes (limit %d bytes)", path, info.Size(), cap)
	}
	data, err := io.ReadAll(io.LimitReader(f, cap+1))
	if err != nil {
		return nil, err
	}
	if int64(len(data)) > cap {
		return nil, fmt.Errorf("%s is too large (limit %d bytes)", path, cap)
	}
	return data, nil
}

// printDiagnostics renders diagnostics the way a human reads them,
// with the offending source line and a caret under the column (v0.10).
func printDiagnostics(diags []diagnostic) {
	for _, d := range diags {
		if d.Line > 0 {
			fmt.Fprintf(os.Stderr, "%s:%d:%d: error: %s\n", d.File, d.Line, d.Column, d.Message)
			if src, err := readBoundedRegular(d.File, 32*1024*1024); err == nil {
				lines := strings.Split(string(src), "\n")
				if d.Line <= len(lines) {
					text := strings.TrimRight(lines[d.Line-1], " \t\r")
					fmt.Fprintf(os.Stderr, "  %s\n", text)
					col := d.Column
					if col < 1 {
						col = 1
					}
					fmt.Fprintf(os.Stderr, "  %s^\n", strings.Repeat(" ", caretOffset(text, col)))
				}
			}
		} else {
			fmt.Fprintf(os.Stderr, "%s: error: %s\n", d.File, d.Message)
		}
	}
}

// caretOffset counts display cells before column col, expanding
// tabs to 4 (audit I-A).
func caretOffset(text string, col int) int {
	n := 0
	for i, r := range []rune(text) {
		if i >= col-1 {
			break
		}
		if r == '\t' {
			n += 4
		} else {
			n++
		}
	}
	return n
}

// formatGrass is the v0.10 formatter: reindent by brace depth
// (4 spaces), trim trailing space, collapse 2+ blank lines, end
// with one newline. Line content is otherwise untouched — strings
// and comments are never rewritten. Braces inside strings/comments
// do not count.
func formatGrass(src string) string {
	var out []string
	depth := 0
	blank := false
	for _, raw := range strings.Split(src, "\n") {
		line := strings.TrimSpace(raw)
		if line == "" {
			if !blank && len(out) > 0 {
				out = append(out, "")
			}
			blank = true
			continue
		}
		blank = false
		opens, closes := braceDelta(line)
		indent := depth
		if strings.HasPrefix(line, "}") {
			indent = depth - 1
		}
		if indent < 0 {
			indent = 0
		}
		out = append(out, strings.Repeat("    ", indent)+line)
		depth += opens - closes
		if depth < 0 {
			depth = 0
		}
	}
	for len(out) > 0 && out[len(out)-1] == "" {
		out = out[:len(out)-1]
	}
	return strings.Join(out, "\n") + "\n"
}

func braceDelta(line string) (opens, closes int) {
	inStr := false
	for i := 0; i < len(line); i++ {
		c := line[i]
		if inStr {
			if c == '\\' {
				i++
			} else if c == '"' {
				inStr = false
			}
			continue
		}
		switch c {
		case '"':
			inStr = true
		case '#':
			return opens, closes
		case '{':
			opens++
		case '}':
			closes++
		}
	}
	return opens, closes
}

// expandGrassTargets (v3.12, CP7) expands fmt targets:
// files pass through, directories contribute their
// non-recursive *.grass entries sorted. A symlinked
// *.grass entry is collected (fmt --check reads through
// it; a rewrite refuses it per file, as before); a
// broken/non-regular *.grass entry is a loud error,
// never a silent skip. Duplicates (same absolute path)
// collapse to the first spelling. Cap 256 files total,
// like grass test.
func expandGrassTargets(targets []string) ([]string, error) {
	var files []string
	seen := map[string]bool{}
	add := func(path string) {
		key := path
		if abs, err := filepath.Abs(path); err == nil {
			key = abs
		}
		if !seen[key] {
			seen[key] = true
			files = append(files, path)
		}
	}
	for _, target := range targets {
		info, err := os.Stat(target)
		if err != nil {
			return nil, fmt.Errorf("fmt target %q: %v", target, err)
		}
		if !info.IsDir() {
			add(target)
			continue
		}
		entries, err := os.ReadDir(target)
		if err != nil {
			return nil, fmt.Errorf("read dir %q: %v", target, err)
		}
		var names []string
		for _, e := range entries {
			if strings.HasSuffix(e.Name(), ".grass") {
				names = append(names, e.Name())
			}
		}
		sort.Strings(names)
		if len(names) == 0 {
			return nil, fmt.Errorf("no .grass files in %q", target)
		}
		for _, name := range names {
			path := filepath.Join(target, name)
			info, err := os.Stat(path)
			if err != nil || !info.Mode().IsRegular() {
				return nil, fmt.Errorf("%s is not a regular file (refusing to format a broken symlink, device, pipe or directory)", path)
			}
			add(path)
		}
	}
	if len(files) > 256 {
		return nil, fmt.Errorf("too many files (%d, limit 256)", len(files))
	}
	return files, nil
}

// cmdFmt (v0.10; CP7 v3.12 multi-target): format one or
// more files/directories in place, or stdin to stdout
// with '-' (the editor format-on-save hook; bounded
// 32 MiB like file reads). --check writes nothing and
// reports EVERY unformatted file, not just the first.
// All targets are processed even when some fail; exit 1
// if any failed, 2 on usage. Unchanged files are not
// rewritten (mtime stays put, so watchers do not loop).
func cmdFmt(args []string) int {
	check := false
	var targets []string
	for _, a := range args {
		switch {
		case a == "--check":
			check = true
		case strings.HasPrefix(a, "-") && a != "-":
			fmt.Fprint(os.Stderr, "usage: grass fmt [--check] <file-or-dir>...\n       grass fmt -  (stdin to stdout)\n")
			return 2
		default:
			targets = append(targets, a)
		}
	}
	if len(targets) == 0 {
		fmt.Fprint(os.Stderr, "usage: grass fmt [--check] <file-or-dir>...\n       grass fmt -  (stdin to stdout)\n")
		return 2
	}
	for _, t := range targets {
		if t == "-" {
			if len(targets) != 1 || check {
				fmt.Fprint(os.Stderr, "usage: grass fmt -  (stdin to stdout; not with --check or other targets)\n")
				return 2
			}
			src, err := io.ReadAll(io.LimitReader(os.Stdin, 32*1024*1024+1))
			if err != nil {
				fmt.Fprintf(os.Stderr, "grass: read stdin: %v\n", err)
				return 1
			}
			if int64(len(src)) > 32*1024*1024 {
				fmt.Fprintf(os.Stderr, "grass: stdin is too large (limit %d bytes)\n", 32*1024*1024)
				return 1
			}
			fmt.Print(formatGrass(string(src)))
			return 0
		}
	}
	files, err := expandGrassTargets(targets)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 2
	}
	failed := false
	for _, file := range files {
		if info, err := os.Lstat(file); err == nil && info.Mode()&os.ModeSymlink != 0 && !check {
			fmt.Fprintf(os.Stderr, "grass: %s is a symlink; refusing to rewrite its target (format the real file)\n", file)
			failed = true
			continue
		}
		src, err := readBoundedRegular(file, 32*1024*1024)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			failed = true
			continue
		}
		formatted := formatGrass(string(src))
		if check {
			if formatted != string(src) {
				fmt.Fprintf(os.Stderr, "grass: %s is not formatted (run: grass fmt %s)\n", file, file)
				failed = true
			}
			continue
		}
		if formatted == string(src) {
			continue
		}
		if err := os.WriteFile(file, []byte(formatted), 0o644); err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			failed = true
		}
	}
	if failed {
		return 1
	}
	return 0
}

// compile compiles and, on failure, prints diagnostics and reports false.
//
// It deliberately does NOT call os.Exit: os.Exit skips deferred calls,
// and the callers that own a temp dir (cmdRun, cmdCheck) register
// `defer os.RemoveAll(dir)` to honour the promise that `grass run` /
// `grass check` leave no binary behind. Exiting here used to leak that
// temp dir on every compile failure (audit F1). Callers decide the exit
// code after their defers have run.
func compile(input, output, mode string) bool {
	policyPath := filepath.Join(filepath.Dir(input), "grass.policy")
	if mode != "auto" {
		fmt.Fprintf(os.Stderr, "grass: --%s is inert since v2.0.0 (reference counting; no ownership trade-off to decide)\n", mode)
	}
	if _, err := os.Lstat(policyPath); err == nil {
		fmt.Fprintf(os.Stderr, "grass: %s is inert since v2.0.0 (reference counting; validated, then ignored)\n", policyPath)
	}
	diags, _ := runGrassc(input, output, mode, policyPath)
	if diags != nil {
		printDiagnostics(diags)
		return false
	}
	return true
}

func defaultOutput(input string) string {
	base := filepath.Base(input)
	name := strings.TrimSuffix(base, filepath.Ext(base))
	if name == "" {
		name = "a.out"
	}
	return name
}

// cmdRun returns the process exit code; main() is the only place that
// calls os.Exit, so every `defer` in this function runs first —
// including the temp-dir cleanup below (audit F1).
func cmdRun(args []string) int {
	args, mode, _ := parseModeFlags(args)
	if len(args) != 1 {
		fmt.Fprint(os.Stderr, "usage: grass run <file.grass> [--interactive|--strict]\n")
		return 2
	}
	input := args[0]
	// Compile into a temp directory so `grass run` never leaves a
	// binary behind in the user's project — on success, on compile
	// failure, and when the built program itself exits non-zero.
	dir, err := os.MkdirTemp("", "grass-run-*")
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: could not create temp dir: %v\n", err)
		return 1
	}
	defer os.RemoveAll(dir)
	out := filepath.Join(dir, "program")
	if !compile(input, out, mode) {
		return 1
	}

	// Run the built program with stdio wired straight through, so the
	// programmer sees its output exactly as the program produced it,
	// and the exit code is the program's exit code.
	cmd := exec.Command(out)
	cmd.Stdin = os.Stdin
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	if err := cmd.Run(); err != nil {
		if exitErr, ok := err.(*exec.ExitError); ok {
			if code := exitErr.ExitCode(); code >= 0 {
				return code
			}
			// Killed by a signal (e.g. the division-by-zero trap):
			// ExitCode() is -1, and os.Exit(-1) would report 255.
			// Use the shell convention, 128 + signal (audit L3).
			if status, ok := exitErr.ProcessState.Sys().(syscall.WaitStatus); ok && status.Signaled() {
				return 128 + int(status.Signal())
			}
			return 1
		}
		fmt.Fprintf(os.Stderr, "grass: could not run the built program: %v\n", err)
		return 1
	}
	return 0
}

func cmdBuild(args []string) int {
	args, mode, _ := parseModeFlags(args)
	if len(args) == 0 || len(args) > 3 {
		fmt.Fprint(os.Stderr, "usage: grass build <file.grass> [-o out] [--interactive|--strict]\n")
		return 2
	}
	input := args[0]
	output := defaultOutput(input)
	for i := 1; i < len(args); i++ {
		if args[i] == "-o" && i+1 < len(args) {
			output = args[i+1]
			i++
		} else {
			fmt.Fprintf(os.Stderr, "grass: unknown argument %q\nusage: grass build <file.grass> [-o out]\n", args[i])
			return 2
		}
	}
	if !compile(input, output, mode) {
		return 1
	}
	fmt.Printf("%s %s\n", stdoutTheme().pass("Built"), output)
	return 0
}

func cmdCheck(args []string) int {
	args, mode, _ := parseModeFlags(args)
	if len(args) != 1 {
		fmt.Fprint(os.Stderr, "usage: grass check <file.grass> [--interactive|--strict]\n")
		return 2
	}
	input := args[0]
	dir, err := os.MkdirTemp("", "grass-check-*")
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: could not create temp dir: %v\n", err)
		return 1
	}
	// Same rule as cmdRun: return, never os.Exit, so this defer runs
	// on the compile-failure path too (audit F1).
	defer os.RemoveAll(dir)
	if !compile(input, filepath.Join(dir, "program"), mode) {
		return 1
	}
	fmt.Printf("%s %s compiles\n", stdoutTheme().pass("OK:"), input)
	return 0
}

// cmdTest (v3.11, CP6): run *_test.grass files. A test file
// is an ordinary Grass program; assert(cond, msg) failures
// exit 1 naming file:line. Directory mode is non-recursive,
// sorted, capped at 256 files; each test compiles to a temp
// binary and runs with a 30s timeout and 64 KiB captured
// output. PASS/FAIL per file, summary, exit 1 on any fail.
// Symlinks (v3.12 LOW fix): a *_test.grass symlink to a
// regular file is followed and run; a broken or
// non-regular *_test.grass entry is a loud SKIP on stderr
// (and fails the run), never silently ignored.
func cmdTest(args []string) int {
	if len(args) > 1 {
		fmt.Fprint(os.Stderr, "usage: grass test [file-or-dir]\n")
		return 2
	}
	target := "."
	if len(args) == 1 {
		target = args[0]
	}
	info, err := os.Stat(target)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: test target %q: %v\n", target, err)
		return 2
	}
	var files []string
	skipped := 0
	if info.IsDir() {
		entries, err := os.ReadDir(target)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: read dir %q: %v\n", target, err)
			return 2
		}
		for _, e := range entries {
			if !strings.HasSuffix(e.Name(), "_test.grass") {
				continue
			}
			path := filepath.Join(target, e.Name())
			// Stat follows symlinks: a link to a regular
			// file is a test; anything else is loud.
			if info, err := os.Stat(path); err == nil && info.Mode().IsRegular() {
				files = append(files, path)
			} else {
				skipped++
				fmt.Fprintf(os.Stderr, "SKIP %s (not a regular file: broken symlink, device, pipe or directory)\n", path)
			}
		}
		sort.Strings(files)
		if len(files) > 256 {
			fmt.Fprintf(os.Stderr, "grass: too many test files (%d, limit 256)\n", len(files))
			return 2
		}
	} else {
		files = []string{target}
	}
	if len(files) == 0 {
		if skipped > 0 {
			fmt.Fprintf(os.Stderr, "grass: no runnable *_test.grass files in %q (%d skipped above)\n", target, skipped)
			return 1
		}
		fmt.Fprintf(os.Stderr, "grass: no *_test.grass files in %q\n", target)
		return 2
	}
	dir, err := os.MkdirTemp("", "grass-test-*")
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: could not create temp dir: %v\n", err)
		return 1
	}
	defer os.RemoveAll(dir)
	passed := 0
	for i, file := range files {
		out := filepath.Join(dir, fmt.Sprintf("test-%d", i))
		if !compile(file, out, "auto") {
			fmt.Printf("FAIL %s (compile)\n", file)
			continue
		}
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		cmd := exec.CommandContext(ctx, out)
		var buf strings.Builder
		cmd.Stdout = &limitedWriter{w: &buf, left: 64 * 1024}
		cmd.Stderr = cmd.Stdout
		runErr := cmd.Run()
		cancel()
		if runErr == nil {
			passed++
			fmt.Printf("PASS %s\n", file)
			continue
		}
		fmt.Printf("FAIL %s (%v)\n", file, runErr)
		for _, line := range strings.Split(strings.TrimRight(buf.String(), "\n"), "\n") {
			if line != "" {
				fmt.Printf("  %s\n", line)
			}
		}
	}
	fmt.Printf("%d/%d tests passed\n", passed, len(files))
	if passed != len(files) || skipped > 0 {
		return 1
	}
	return 0
}

// limitedWriter caps captured test output; excess is dropped,
// never a pipe deadlock (the writer always reports success).
type limitedWriter struct {
	w    *strings.Builder
	left int
}

func (l *limitedWriter) Write(p []byte) (int, error) {
	if l.left > 0 {
		n := len(p)
		if n > l.left {
			n = l.left
		}
		l.w.Write(p[:n])
		l.left -= n
	}
	return len(p), nil
}

func cmdVersion(extra []string) int {
	// `version` takes no arguments. It used to silently ignore them,
	// so `grass version --typo` printed versions and exited 0 as if
	// everything were fine (audit I1). run/build/check already reject
	// wrong arg counts; version was the only command that didn't.
	if len(extra) > 0 {
		fmt.Fprintf(os.Stderr, "grass: 'version' takes no arguments (got %q)\n\n%s", extra[0], usageFor(stderrTheme()))
		return 2
	}
	// Environment information (v3.1.0), after the two version
	// lines: build-termux.sh parses those first lines by field,
	// so they keep their exact plain shape (color only on tty,
	// and its capture is a pipe, hence plain).
	t := stdoutTheme()
	fmt.Printf("%s %s\n", t.wordmark("grass"), version)
	grassc, err := findGrassc()
	if err != nil {
		fmt.Println("grassc: not found (run `cargo build --release` in compiler/)")
		fmt.Printf("%s  %s/%s\n", t.muted("platform"), runtime.GOOS, runtime.GOARCH)
		return 0
	}
	out, err := exec.Command(grassc, "--version").Output()
	if err == nil {
		fmt.Printf("%s", out)
	} else {
		fmt.Printf("grassc: found at %s but --version failed: %v\n", grassc, err)
	}
	fmt.Printf("%s  %s/%s\n", t.muted("platform"), runtime.GOOS, runtime.GOARCH)
	fmt.Printf("%s  %s\n", t.muted("compiler"), grassc)
	return 0
}

// main is the ONLY place that calls os.Exit. Every command returns its
// exit code instead, so deferred cleanup in the commands always runs.
func main() {
	os.Exit(run(os.Args[1:]))
}

func run(args []string) int {
	if len(args) < 1 {
		fmt.Fprint(os.Stderr, usageFor(stderrTheme()))
		return 2
	}
	switch args[0] {
	case "run":
		return cmdRun(args[1:])
	case "build":
		return cmdBuild(args[1:])
	case "check":
		return cmdCheck(args[1:])
	case "fmt":
		return cmdFmt(args[1:])
	case "test":
		return cmdTest(args[1:])
	case "version":
		return cmdVersion(args[1:])
	case "-h", "--help", "help":
		if len(args) > 1 {
			fmt.Fprintf(os.Stderr, "grass: '%s' takes no arguments (got %q)\n\n%s", args[0], args[1], usageFor(stderrTheme()))
			return 2
		}
		fmt.Print(usageFor(stdoutTheme()))
		return 0
	default:
		fmt.Fprintf(os.Stderr, "grass: unknown command %q\n\n%s", args[0], usageFor(stderrTheme()))
		return 2
	}
}
