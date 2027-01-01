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
	"crypto/sha256"
	"encoding/hex"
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

const version = "3.29.5"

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
	return t.identity() + usageBody(t)
}

// usageStyled is the stdout help surface in styled mode:
// the sprout header replaces the identity frame (one
// header per invocation). Quiet suppresses the header.
func usageStyled() string {
	if style.styled() && !style.quiet {
		return sproutHeader(style.color()) + usageBody(stdoutTheme())
	}
	return usageFor(stdoutTheme())
}

func usageBody(t theme) string {
	return `
` + t.sage("Usage:") + `
  grass run <file.grass>
      compile and run the program
  grass repl
      interactive session: statements,
      bare expressions echo, :help inside
      (replays the session; see :help)
  grass watch [--interval ms] <file.grass>
      compile and run; rerun on change
      to the file or its imports
      (poll + hash; Ctrl-C stops)
  grass build <file.grass> [-o out]
      compile to a native executable
  grass build --target wasm32 <file.grass>
      compile the whole language to .wasm
      (full parity; see README)
  grass check <file.grass>
      check only; leave no binary behind
  grass fmt [--check] <file-or-dir>...
      format .grass files in place
      (dir: non-recursive; '-' = stdin)
  grass test [--no-cache] [file-or-dir]
      run *_test.grass (default: .);
      unchanged passes are cached
  grass lock <file.grass>
      pin entry + imports in grass.lock
  grass verify <file.grass>
      read-only check against grass.lock
  grass add [--registry dir] name@ver [entry]
      pin a local-registry package
      in grass.lock (no network)
  grass list [--registry dir]
      list local registry packages
  grass verify-contract [--yes] <preview.json>
      offline preview of a contract call;
      never signs, never sends
  grass lsp
      language server (stdio):
      diagnostics, hover, completion
  grass doc <file.grass> [-o out.md]
      Markdown API docs for the file
      and its imports (read-only)
  grass version
      versions and environment

Report commands: tree on a terminal,
plain when piped. --pretty forces the
tree; --quiet keeps only failures.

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
func runGrassc(input, output, mode, policyPath, target string) ([]diagnostic, []decision) {
	return runGrasscContext(context.Background(), input, output, mode, policyPath, target)
}

// runGrasscContext is runGrassc with cancellation (v3.22 watch):
// cancelling ctx kills grassc's whole process group, so the cc
// link step grassc spawned does not outlive a Ctrl-C. Only the
// cancellable form sets a process group; plain run/build/check
// keep their exact previous process shape.
func runGrasscContext(ctx context.Context, input, output, mode, policyPath, target string) ([]diagnostic, []decision) {
	grassc, err := findGrassc()
	if err != nil {
		return []diagnostic{{File: input, Message: err.Error()}}, nil
	}
	args := []string{"compile", input, "-o", output, "--diagnostics-json", "--mode", mode}
	if target != "" && target != "native" {
		args = append(args, "--target", target)
	}
	// Lstat, not Stat: a dangling grass.policy symlink must reach
	// grassc and error there, not silently mean "no policy"
	// (audit SA7-8).
	if _, err := os.Lstat(policyPath); err == nil {
		args = append(args, "--policy", policyPath)
	}
	cmd := exec.CommandContext(ctx, grassc, args...)
	grouped := ctx != context.Background()
	if grouped {
		setProcessGroupKill(cmd)
	}
	// JSON diagnostics come on stdout; anything else (linker chatter,
	// crashes) comes on stderr. Keep them apart so JSON stays parseable.
	var stdout, stderr strings.Builder
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := runMaybeGroupCommand(cmd, grouped); err != nil {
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

// writeFileAtomic (v3.13, CP7 MEDIUM fix) replaces path
// with data via a temp file in the same directory:
// write, fsync, chmod to mode, rename, fsync the
// directory. A failed write (disk full, RLIMIT_FSIZE)
// leaves the original byte-identical and removes the
// temp file; a SIGKILL/power loss mid-write cannot run
// that cleanup, so a `.grass-tmp-*` temp file may be
// left behind (the original is still byte-identical
// until the rename lands) — disclosed, not hidden
// (v3.13.1 CP8 LOW);
// the in-place os.WriteFile it replaces truncated the
// file first, so one failure destroyed the source, and
// a multi-file batch destroyed each file in turn.
// Rename swaps the inode: hard links to the old file
// keep the old content, and ownership/xattrs are the
// temp file's, not preserved. Mode (including
// setuid/setgid/sticky) is preserved. If before is
// non-nil and the file changed since it was read
// (size/mtime), the write is refused instead of
// clobbering the newer content.
func writeFileAtomic(path string, data []byte, mode os.FileMode, before os.FileInfo) error {
	dir := filepath.Dir(path)
	tmp, err := os.CreateTemp(dir, "."+filepath.Base(path)+".grass-tmp-*")
	if err != nil {
		return err
	}
	tmpName := tmp.Name()
	fail := func(err error) error {
		tmp.Close()
		os.Remove(tmpName)
		return err
	}
	if _, err := tmp.Write(data); err != nil {
		return fail(err)
	}
	if err := tmp.Chmod(mode); err != nil {
		return fail(err)
	}
	if err := tmp.Sync(); err != nil {
		return fail(err)
	}
	if err := tmp.Close(); err != nil {
		os.Remove(tmpName)
		return err
	}
	if before != nil {
		now, err := os.Stat(path)
		if err != nil {
			os.Remove(tmpName)
			return err
		}
		if now.Size() != before.Size() || !now.ModTime().Equal(before.ModTime()) {
			os.Remove(tmpName)
			return fmt.Errorf("%s changed while it was being processed; refusing to overwrite the newer content", path)
		}
	}
	if err := os.Rename(tmpName, path); err != nil {
		os.Remove(tmpName)
		return err
	}
	// The rename landed; a directory fsync failure only
	// weakens crash durability, so name that exactly
	// instead of claiming the write failed.
	d, err := os.Open(dir)
	if err != nil {
		return fmt.Errorf("%s was replaced, but its directory could not be opened to fsync: %v", path, err)
	}
	defer d.Close()
	if err := d.Sync(); err != nil {
		return fmt.Errorf("%s was replaced, but fsyncing its directory failed: %v", path, err)
	}
	return nil
}

// expandGrassTargets (v3.12, CP7; v3.13 LOW fixes)
// expands fmt targets: files pass through, directories
// contribute their non-recursive *.grass entries sorted.
// Expansion failures are per-target errors, collected
// and returned alongside the files that did expand, so
// one bad target no longer aborts the whole batch with
// zero files processed (the v3.12 claim said all
// targets were processed; expansion contradicted it).
// Duplicates collapse by canonical path (symlinks
// resolved), so the same file named three ways formats
// once; a spelling with no symlink component wins over
// one that passes through a symlink. Symlink policy is
// uniform: a rewrite never follows a symlink — leaf,
// directory target (trailing slash included), or any
// parent component of the named path; --check reads
// through all of them. Cap 256 files:
// beyond it the excess is an error and only the first
// 256 are processed.
func expandGrassTargets(targets []string, check bool) ([]string, []error) {
	var files []string
	var errs []error
	index := map[string]int{}
	add := func(path string) {
		key := path
		if canon, err := filepath.EvalSymlinks(path); err == nil {
			key = canon
		} else if abs, err := filepath.Abs(path); err == nil {
			key = abs
		}
		if i, dup := index[key]; dup {
			// Prefer the spelling with no symlink
			// component: it is the one a rewrite accepts.
			if _, bad := symlinkComponent(files[i]); bad {
				if _, bad := symlinkComponent(path); !bad {
					files[i] = path
				}
			}
			return
		}
		index[key] = len(files)
		files = append(files, path)
	}
	for _, target := range targets {
		info, err := os.Stat(target)
		if err != nil {
			errs = append(errs, fmt.Errorf("fmt target %q: %v", target, err))
			continue
		}
		if !info.IsDir() {
			add(target)
			continue
		}
		if comp, bad := symlinkComponent(target); bad && !check {
			errs = append(errs, fmt.Errorf("%s is a symlinked directory (via %s); refusing to rewrite through it (format the real directory)", target, comp))
			continue
		}
		entries, err := os.ReadDir(target)
		if err != nil {
			errs = append(errs, fmt.Errorf("read dir %q: %v", target, err))
			continue
		}
		var names []string
		for _, e := range entries {
			if strings.HasSuffix(e.Name(), ".grass") {
				names = append(names, e.Name())
			}
		}
		sort.Strings(names)
		if len(names) == 0 {
			errs = append(errs, fmt.Errorf("no .grass files in %q", target))
			continue
		}
		for _, name := range names {
			path := filepath.Join(target, name)
			info, err := os.Stat(path)
			if err != nil || !info.Mode().IsRegular() {
				errs = append(errs, fmt.Errorf("%s is not a regular file (refusing to format a broken symlink, device, pipe or directory)", path))
				continue
			}
			add(path)
		}
	}
	if len(files) > 256 {
		errs = append(errs, fmt.Errorf("too many files (%d, limit 256); only the first 256 are processed", len(files)))
		files = files[:256]
	}
	return files, errs
}

func isSymlink(path string) bool {
	// Trim trailing separators only: Lstat("link/")
	// follows the link on Linux (the trailing slash
	// forces directory resolution), which let
	// `grass fmt link/` rewrite through a symlinked
	// directory (v3.13.1 CP8 LOW). Never Clean here:
	// Clean lexically cancels `link/..` to nothing, so
	// the symlink component vanished before it was
	// judged (v3.14 FMT-DOTDOT-SYMLINK).
	trimmed := strings.TrimRight(path, string(filepath.Separator))
	if trimmed == "" {
		trimmed = string(filepath.Separator)
	}
	info, err := os.Lstat(trimmed)
	return err == nil && info.Mode()&os.ModeSymlink != 0
}

// symlinkComponent reports the first component of the
// named path that is a symlink, leaf or parent, so a
// rewrite can refuse `link/file.grass` and
// `link/subdir/` as firmly as `link.grass` itself
// (v3.13.1 CP8 LOW: only the leaf was checked, so a
// symlinked parent was silently followed). Components
// are judged exactly as named, WITHOUT lexical
// cleaning: `sublink/../real/inner.grass` names the
// symlink sublink, and a following `..` does not
// un-name it — the kernel resolves `..` after
// following the link, into the target's parent, which
// is not where lexical cancellation pretends it lands
// (v3.14 FMT-DOTDOT-SYMLINK). "." and ".." themselves
// are not symlinks, and ancestors above a relative
// path are the caller's cwd, not part of the named
// path. The prefix handed to Lstat keeps every named
// component, `..` included, so each judgement is about
// the path the user actually wrote.
func symlinkComponent(path string) (string, bool) {
	vol := filepath.VolumeName(path)
	rest := path[len(vol):]
	prefix := vol
	if filepath.IsAbs(path) {
		prefix += string(filepath.Separator)
		rest = strings.TrimPrefix(rest, string(filepath.Separator))
	}
	for _, part := range strings.Split(rest, string(filepath.Separator)) {
		if part == "" {
			continue
		}
		if prefix == "" || strings.HasSuffix(prefix, string(filepath.Separator)) {
			prefix += part
		} else {
			prefix += string(filepath.Separator) + part
		}
		if part == "." || part == ".." {
			continue
		}
		if isSymlink(prefix) {
			return prefix, true
		}
	}
	return "", false
}

// cmdFmt (v0.10; CP7 v3.12 multi-target; v3.13 atomic):
// format one or more files/directories in place, or
// stdin to stdout with '-' (the editor format-on-save
// hook; bounded 32 MiB like file reads). --check writes
// nothing and reports EVERY unformatted file, not just
// the first; its advice names the real file when the
// checked path is a symlink (the advice used to name
// the symlink, which a rewrite then refused). Expansion
// and per-file read/symlink failures do not stop the
// batch; a WRITE failure stops it immediately, so a
// full disk cannot march through 256 files — with the
// atomic writer each file is either fully replaced or
// byte-identical either way. Exit 1 if anything failed,
// 2 on usage. Unchanged files are not rewritten (mtime
// stays put, so watchers do not loop).
func cmdFmt(args []string) int {
	args = parseStyleFlags(args)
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
	files, errs := expandGrassTargets(targets, check)
	failed := false
	// Styled report rows (v3.14): collected alongside the
	// exact plain/stderr output, rendered only when
	// styled. Plain mode prints nothing extra. Expansion
	// errors are rows too: an all-expansion-failure batch
	// used to render an empty tree (v3.14 audit LOW).
	var entries []treeEntry
	for _, err := range errs {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		entries = append(entries, treeEntry{label: "expansion", suffix: "error", details: []string{err.Error()}})
		failed = true
	}
	fileEntries := 0
	formattedCount, unchangedCount := 0, 0
	title := "grass fmt"
	if check {
		title = "grass fmt --check"
	}
	summary := func() string {
		if check {
			good := 0
			for _, e := range entries {
				if e.ok {
					good++
				}
			}
			s := fmt.Sprintf("%d/%d formatted", good, fileEntries)
			if bad := fileEntries - good; bad > 0 {
				s += fmt.Sprintf(" · %d needs formatting", bad)
			}
			return s
		}
		var parts []string
		if formattedCount > 0 {
			parts = append(parts, fmt.Sprintf("%d formatted", formattedCount))
		}
		if unchangedCount > 0 {
			parts = append(parts, fmt.Sprintf("%d unchanged", unchangedCount))
		}
		if len(parts) == 0 {
			parts = append(parts, "0 formatted")
		}
		return strings.Join(parts, " · ")
	}
	for i, file := range files {
		fileEntries++
		if comp, bad := symlinkComponent(file); bad && !check {
			fmt.Fprintf(os.Stderr, "grass: %s passes through the symlink %s; refusing to rewrite its target (format the real file)\n", file, comp)
			entries = append(entries, treeEntry{label: file, suffix: "refused (symlink)", details: []string{"passes through the symlink " + comp}})
			failed = true
			continue
		}
		before, err := os.Stat(file)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			entries = append(entries, treeEntry{label: file, suffix: "error", details: []string{err.Error()}})
			failed = true
			continue
		}
		src, err := readBoundedRegular(file, 32*1024*1024)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			entries = append(entries, treeEntry{label: file, suffix: "error", details: []string{err.Error()}})
			failed = true
			continue
		}
		formatted := formatGrass(string(src))
		if check {
			if formatted != string(src) {
				advice := file
				if real, err := filepath.EvalSymlinks(file); err == nil {
					advice = real
				}
				fmt.Fprintf(os.Stderr, "grass: %s is not formatted (run: grass fmt %s)\n", file, advice)
				entries = append(entries, treeEntry{label: file, suffix: "needs formatting", details: []string{"run: grass fmt " + advice}})
				failed = true
			} else {
				entries = append(entries, treeEntry{label: file, ok: true, suffix: "formatted"})
			}
			continue
		}
		if formatted == string(src) {
			unchangedCount++
			entries = append(entries, treeEntry{label: file, ok: true, suffix: "unchanged"})
			continue
		}
		// A file this process cannot write stays
		// unwritten: rename would happily replace it
		// through a writable directory, which in-place
		// write never could. Writability is the
		// applicable permission class (owner/group/
		// other for this process), not just the owner
		// bit: that bit may be set for someone else,
		// or clear while group/other grants the write
		// (v3.13.1 CP8 LOW).
		if !fileWritable(file) {
			fmt.Fprintf(os.Stderr, "grass: %s is read-only; refusing to rewrite it\n", file)
			entries = append(entries, treeEntry{label: file, suffix: "read-only"})
			failed = true
			continue
		}
		if err := writeFileAtomic(file, []byte(formatted), before.Mode(), before); err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			entries = append(entries, treeEntry{label: file, suffix: "error", details: []string{err.Error()}})
			if remaining := len(files) - i - 1; remaining > 0 {
				fmt.Fprintf(os.Stderr, "grass: stopping after the write failure; %d file(s) not processed\n", remaining)
			}
			printTree(title, entries, summary())
			return 1
		}
		formattedCount++
		entries = append(entries, treeEntry{label: file, ok: true, suffix: "formatted"})
	}
	printTree(title, entries, summary())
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
	return compileTarget(input, output, mode, "native")
}

func compileTarget(input, output, mode, target string) bool {
	policyPath := filepath.Join(filepath.Dir(input), "grass.policy")
	if mode != "auto" {
		fmt.Fprintf(os.Stderr, "grass: --%s is inert since v2.0.0 (reference counting; no ownership trade-off to decide)\n", mode)
	}
	if _, err := os.Lstat(policyPath); err == nil {
		fmt.Fprintf(os.Stderr, "grass: %s is inert since v2.0.0 (reference counting; validated, then ignored)\n", policyPath)
	}
	diags, _ := runGrassc(input, output, mode, policyPath, target)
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
	args = parseStyleFlags(args)
	if hasTargetFlag(args) {
		fmt.Fprint(os.Stderr, "grass: 'run' does not take --target (it compiles and runs native; use 'grass build --target wasm32' for a .wasm module)\n")
		return 2
	}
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

// hasTargetFlag reports whether args carry --target in either
// spelling, for commands that do not accept it (run/check):
// naming the flag beats a bare usage line, and silently running
// native when wasm32 was asked for would be a lie.
func hasTargetFlag(args []string) bool {
	for _, arg := range args {
		if arg == "--target" || strings.HasPrefix(arg, "--target=") {
			return true
		}
	}
	return false
}

func cmdBuild(args []string) int {
	args = parseStyleFlags(args)
	args, mode, _ := parseModeFlags(args)
	const buildUsage = "usage: grass build [--target native|wasm32] <file.grass> [-o out] [--interactive|--strict]\n"
	var input, output, target string
	inputSet, outputSet, targetSet := false, false, false
	for i := 0; i < len(args); i++ {
		arg := args[i]
		switch {
		case arg == "-o":
			if outputSet || i+1 >= len(args) {
				fmt.Fprint(os.Stderr, buildUsage)
				return 2
			}
			outputSet = true
			output = args[i+1]
			i++
		case arg == "--target" || strings.HasPrefix(arg, "--target="):
			if targetSet {
				fmt.Fprint(os.Stderr, "grass: --target given twice (keep one)\n"+buildUsage)
				return 2
			}
			targetSet = true
			if arg == "--target" {
				if i+1 >= len(args) {
					fmt.Fprint(os.Stderr, "grass: --target needs native or wasm32\n"+buildUsage)
					return 2
				}
				target = args[i+1]
				i++
			} else {
				target = strings.TrimPrefix(arg, "--target=")
			}
			if target != "native" && target != "wasm32" {
				fmt.Fprintf(os.Stderr, "grass: --target must be native or wasm32 (got %q)\n%s", target, buildUsage)
				return 2
			}
		case strings.HasPrefix(arg, "-"):
			fmt.Fprintf(os.Stderr, "grass: unknown argument %q\n%s", arg, buildUsage)
			return 2
		case !inputSet:
			inputSet = true
			input = arg
		default:
			fmt.Fprintf(os.Stderr, "grass: unknown argument %q\n%s", arg, buildUsage)
			return 2
		}
	}
	if !inputSet {
		fmt.Fprint(os.Stderr, buildUsage)
		return 2
	}
	if target == "" {
		target = "native"
	}
	if !outputSet {
		output = defaultOutput(input)
		if target == "wasm32" {
			// defaultOutput strips the source extension;
			// a wasm module says so in its name.
			output += ".wasm"
		}
	}
	if !compileTarget(input, output, mode, target) {
		return 1
	}
	if style.styled() {
		printTree("grass build", []treeEntry{{label: output, ok: true, suffix: "built"}}, "")
	} else if !style.quiet {
		fmt.Printf("%s %s\n", stdoutTheme().pass("Built"), output)
	}
	return 0
}

func cmdCheck(args []string) int {
	args = parseStyleFlags(args)
	if hasTargetFlag(args) {
		fmt.Fprint(os.Stderr, "grass: 'check' does not take --target (it checks the native compile; use 'grass build --target wasm32' for wasm)\n")
		return 2
	}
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
	if style.styled() {
		printTree("grass check", []treeEntry{{label: input, ok: true, suffix: "compiles"}}, "")
	} else if !style.quiet {
		fmt.Printf("%s %s compiles\n", stdoutTheme().pass("OK:"), input)
	}
	return 0
}

// ---- CP8 ecosystem (v3.13): local dependency lockfile
// + read-only verifier. The decision (BUILD-REPORT
// §70): no registry, no network fetch, no semver
// resolution, no manifest — imports stay local files
// (CP3). v3.19 (§81) adds the local-first registry on
// top: exact name@version pins in grass.lock v2,
// resolved by grassc only through the pin, still no
// network fetch (registry.go). What an agent
// workflow needs before running
// code it did not write is proof the code is the code
// that was reviewed: `grass lock` pins the entry file
// plus every transitive import by sha256 in grass.lock
// next to the entry; `grass verify` recomputes and
// reports drift, writing nothing, compiling nothing,
// running nothing. The file list comes from grassc
// deps — the compiler's own loader — so the lock can
// never disagree with what would be compiled. Paths
// are relative to the lock directory, so a checkout
// can move as a tree. Verify is a point-in-time check,
// not a guarantee about a later run (TOCTOU stated).

type lockEntry struct {
	Path   string `json:"path"`
	SHA256 string `json:"sha256"`
	Bytes  int64  `json:"bytes"`
}

type lockFile struct {
	Version  int          `json:"version"`
	Entry    string       `json:"entry"`
	Files    []lockEntry  `json:"files"`
	Packages []packagePin `json:"packages,omitempty"`
}

// depsFiles asks grassc for the canonical entry+imports
// list. Diagnostics print exactly like compile errors.
func depsFiles(input string) ([]string, bool) {
	return depsFilesMode(input, false)
}

// depsFilesMode is depsFiles with a quiet form for the
// test cache (v3.15): a cache lookup that cannot list
// the closure simply does not skip, and the compile
// that follows reports the real error — printing the
// deps diagnostics too would say everything twice.
func depsFilesMode(input string, quiet bool) ([]string, bool) {
	files, _, diags, ok := depsFilesDiag(context.Background(), input)
	if !ok && !quiet {
		printDiagnostics(diags)
	}
	return files, ok
}

// depsFilesDiag is depsFiles returning the diagnostics instead
// of printing them (v3.22 watch: it reports them itself and
// adds the named files to its watch set), with cancellation so
// Ctrl-C during a deps call does not wait on grassc. The
// second list is deps' "watch" list (v3.25.1): the unresolved
// spelling of the entry and every import edge, absolutised
// without resolving symlinks, so watch sees a symlink
// repoint the canonical list cannot. An older grassc without
// the key falls back to the canonical list.
func depsFilesDiag(ctx context.Context, input string) ([]string, []string, []diagnostic, bool) {
	grassc, err := findGrassc()
	if err != nil {
		return nil, nil, []diagnostic{{File: input, Message: err.Error()}}, false
	}
	cmd := exec.CommandContext(ctx, grassc, "deps", input)
	grouped := ctx != context.Background()
	if grouped {
		setProcessGroupKill(cmd)
	}
	var stdout, stderr strings.Builder
	cmd.Stdout = &stdout
	cmd.Stderr = &stderr
	if err := runMaybeGroupCommand(cmd, grouped); err != nil {
		var doc diagnosticsDoc
		if jerr := json.Unmarshal([]byte(stdout.String()), &doc); jerr == nil && len(doc.Diagnostics) > 0 {
			return nil, nil, doc.Diagnostics, false
		}
		msg := strings.TrimSpace(stdout.String() + "\n" + stderr.String())
		if msg == "" {
			msg = fmt.Sprintf("grassc failed with no message (exit: %v)", err)
		}
		return nil, nil, []diagnostic{{File: input, Message: msg}}, false
	}
	var doc struct {
		Files []string `json:"files"`
		Watch []string `json:"watch"`
	}
	if err := json.Unmarshal([]byte(stdout.String()), &doc); err != nil || len(doc.Files) == 0 {
		return nil, nil, []diagnostic{{File: input, Message: "grassc deps returned no file list"}}, false
	}
	watch := doc.Watch
	if len(watch) == 0 {
		watch = doc.Files
	}
	for i, w := range watch {
		if abs, err := filepath.Abs(w); err == nil {
			watch[i] = abs
		}
	}
	return doc.Files, watch, nil, true
}

// currentLock hashes the entry plus transitive imports
// into lockfile shape. lockDir is the canonical entry
// directory; recorded paths are relative to it.
func currentLock(input string) (*lockFile, string, bool) {
	files, ok := depsFiles(input)
	if !ok {
		return nil, "", false
	}
	absInput, err := filepath.Abs(input)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return nil, "", false
	}
	entryCanon, err := filepath.EvalSymlinks(absInput)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return nil, "", false
	}
	lockDir := filepath.Dir(entryCanon)
	rel := func(p string) string {
		if r, err := filepath.Rel(lockDir, p); err == nil {
			return r
		}
		return p
	}
	lock := &lockFile{Version: 1, Entry: rel(entryCanon)}
	for _, f := range files {
		data, err := readBoundedRegular(f, 32*1024*1024)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			return nil, "", false
		}
		sum := sha256.Sum256(data)
		lock.Files = append(lock.Files, lockEntry{
			Path:   rel(f),
			SHA256: hex.EncodeToString(sum[:]),
			Bytes:  int64(len(data)),
		})
	}
	sort.Slice(lock.Files, func(i, j int) bool { return lock.Files[i].Path < lock.Files[j].Path })
	return lock, lockDir, true
}

func cmdLock(args []string) int {
	args = parseStyleFlags(args)
	if len(args) != 1 {
		fmt.Fprint(os.Stderr, "usage: grass lock <file.grass>\n")
		return 2
	}
	lock, lockDir, ok := currentLock(args[0])
	if !ok {
		return 1
	}
	lockPath := filepath.Join(lockDir, "grass.lock")
	// Package pins survive a re-lock (v3.19): refreshing
	// file hashes must not silently drop the registry
	// pins the imports resolve through. A malformed
	// existing lock is refused, not overwritten, for
	// the same reason.
	if _, err := os.Lstat(lockPath); err == nil {
		existing, err := parseLockFile(lockPath)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v (fix or remove it; refusing to drop its pins)\n", err)
			return 1
		}
		lock.Packages = existing.Packages
		if len(lock.Packages) > 0 {
			lock.Version = 2
		}
	}
	if err := writeLockFile(lockPath, lock); err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 1
	}
	if style.styled() {
		var entries []treeEntry
		for _, f := range lock.Files {
			entries = append(entries, treeEntry{label: f.Path, ok: true, suffix: "pinned"})
		}
		noun := "files"
		if len(lock.Files) == 1 {
			noun = "file"
		}
		printTree("grass lock "+args[0], entries,
			fmt.Sprintf("grass.lock written · %d %s", len(lock.Files), noun))
	} else if !style.quiet {
		fmt.Printf("%s %s (%d files pinned)\n", stdoutTheme().pass("Locked"), lockPath, len(lock.Files))
	}
	return 0
}

func cmdVerify(args []string) int {
	args = parseStyleFlags(args)
	if len(args) != 1 {
		fmt.Fprint(os.Stderr, "usage: grass verify <file.grass>\n")
		return 2
	}
	current, lockDir, ok := currentLock(args[0])
	if !ok {
		return 1
	}
	lockPath := filepath.Join(lockDir, "grass.lock")
	// Strict parse (registry.go): exactly one JSON
	// value — trailing garbage is malformed, not a
	// pass (v3.13.1 CP8 LOW) — versions 1 and 2, every
	// file and package pin validated.
	pinned, err := parseLockFile(lockPath)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v (run: grass lock %s)\n", err, args[0])
		return 1
	}
	if pinned.Entry != current.Entry {
		fmt.Fprintf(os.Stderr, "grass: %s pins entry %q, not %q (run: grass lock %s)\n", lockPath, pinned.Entry, current.Entry, args[0])
		return 1
	}
	want := map[string]lockEntry{}
	for _, f := range pinned.Files {
		want[f.Path] = f
	}
	var drift []string
	var entries []treeEntry
	seen := map[string]bool{}
	for _, f := range current.Files {
		seen[f.Path] = true
		w, pinnedFile := want[f.Path]
		switch {
		case !pinnedFile:
			drift = append(drift, fmt.Sprintf("added   %s (not in grass.lock)", f.Path))
			entries = append(entries, treeEntry{label: f.Path, suffix: "added (not in grass.lock)"})
		case w.SHA256 != f.SHA256 || w.Bytes != f.Bytes:
			drift = append(drift, fmt.Sprintf("changed %s", f.Path))
			entries = append(entries, treeEntry{label: f.Path, suffix: "changed"})
		default:
			entries = append(entries, treeEntry{label: f.Path, ok: true})
		}
	}
	for path := range want {
		if !seen[path] {
			drift = append(drift, fmt.Sprintf("removed %s (in grass.lock, no longer imported)", path))
			entries = append(entries, treeEntry{label: path, suffix: "removed (no longer imported)"})
		}
	}
	// Package pins are verified even when nothing
	// imports them yet (v3.19): the pinned file must
	// still be the reviewed bytes. An imported package
	// already failed in grassc deps on hash mismatch,
	// so this also covers the not-yet-imported pin.
	for _, p := range pinned.Packages {
		label := p.Name + "@" + p.Version
		pkgPath := p.Path
		if !filepath.IsAbs(pkgPath) {
			pkgPath = filepath.Join(lockDir, pkgPath)
		}
		data, err := readBoundedRegular(pkgPath, 32*1024*1024)
		if err != nil {
			drift = append(drift, fmt.Sprintf("package %s unreadable (%v)", label, err))
			entries = append(entries, treeEntry{label: label, suffix: "unreadable"})
			continue
		}
		sum := sha256.Sum256(data)
		if hex.EncodeToString(sum[:]) != p.SHA256 || int64(len(data)) != p.Bytes {
			drift = append(drift, fmt.Sprintf("package %s changed %s", label, p.Path))
			entries = append(entries, treeEntry{label: label, suffix: "changed"})
		} else {
			entries = append(entries, treeEntry{label: label, ok: true, suffix: "pinned"})
		}
	}
	sort.Slice(entries, func(i, j int) bool { return entries[i].label < entries[j].label })
	if len(drift) > 0 {
		sort.Strings(drift)
		for _, d := range drift {
			fmt.Fprintf(os.Stderr, "grass: %s\n", d)
		}
		fmt.Fprintf(os.Stderr, "grass: %s does not match grass.lock; review the change, then re-run: grass lock %s\n", args[0], args[0])
		printTree("grass verify", entries, "verify failed · run: grass lock "+args[0])
		return 1
	}
	if style.styled() {
		printTree("grass verify", entries,
			fmt.Sprintf("verify passed · %d files", len(current.Files)))
	} else if !style.quiet {
		fmt.Printf("%s %s matches grass.lock (%d files)\n", stdoutTheme().pass("OK:"), args[0], len(current.Files))
	}
	return 0
}

// ---- Skip unchanged tests (v3.15, Blood-inspired).
// A test that passed is not recompiled or rerun while
// everything that decided the pass is unchanged: the
// test file plus every transitive import (the grassc
// deps closure, the same list `grass lock` pins), the
// grass version, the grass and grassc binaries
// themselves, the compile environment (CC as named
// and as resolved, GRASS_GRASSC), the grass.policy
// beside the test file, the platform, and the working
// directory the test ran in (v3.15.1: the first cut
// hashed only source+grassc, so an invalid policy or
// CC=/bin/false after a pass still reported CACHED).
// Environment state is hashed exactly — present-empty
// is not absent (v3.18.1: CC='' used to normalize to
// the unset default cc here while grassc ran "" and
// failed, so CACHED masked a linker failure), and
// the variables the C driver, linker, and loader
// consult are hashed too (see driverEnvNames).
// The record is .grass-test-cache.json in the tested
// directory (or the single test file's directory):
// {"version":1,"grass":"<version>","tests":{<path
// relative to that directory>: <sha256 closure hash>}}.
// Only passes are recorded; a failure deletes the
// entry. A missing, unreadable, or corrupt cache — bad
// JSON, trailing data, wrong version, malformed hash —
// is an empty cache: everything reruns, never a skip
// on a guess, and the next write replaces it.
// --no-cache neither reads nor writes it.
//
// The honest limit, stated: the hash covers source,
// not the world. A test that reads files, env, the
// network, the clock, or exec output can pass once and
// be skipped while that world changes; such tests
// belong under --no-cache. The cache is also only as
// trustworthy as the directory: anyone who can write
// it can forge a pass, exactly like a Makefile
// timestamp — delete it (or --no-cache) when the
// directory is not yours. A cache write failure warns
// on stderr and changes no exit code: the cache is an
// optimization, never a gate.
//
// Concurrent runs (v3.15.1): a run never writes back
// the snapshot it loaded — that resurrected entries a
// concurrent run had evicted for failing. It records
// only its own deltas (passes set; failures and
// deps/closure failures evict) and, under an advisory
// lock on .grass-test-cache.json.lock, re-reads the
// cache and applies the deltas to the fresh state.
// The lock wait is bounded (v3.18.1): a holder that
// never releases costs a warning and no cache update,
// never a hung test run — the cache is an
// optimization, so giving up on it is always safe.

const testCacheName = ".grass-test-cache.json"

// cacheLockTimeout bounds the advisory-lock wait in
// saveTestCache. A legitimate holder only re-reads,
// merges, and rewrites a small JSON file, so seconds
// of contention mean a stuck or hostile holder.
const cacheLockTimeout = 5 * time.Second

type testCache struct {
	Version int               `json:"version"`
	Grass   string            `json:"grass"`
	Tests   map[string]string `json:"tests"`
}

// loadTestCache reads the cache strictly; any doubt is
// an empty map (rerun everything).
func loadTestCache(path string) map[string]string {
	empty := map[string]string{}
	raw, err := readBoundedRegular(path, 1024*1024)
	if err != nil {
		return empty
	}
	if err := checkDuplicateJSONKeys(raw); err != nil {
		return empty
	}
	var cache testCache
	dec := json.NewDecoder(strings.NewReader(string(raw)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&cache); err != nil {
		return empty
	}
	var extra any
	if err := dec.Decode(&extra); err != io.EOF {
		return empty
	}
	if cache.Version != 1 || cache.Grass != version || len(cache.Tests) > 4096 {
		return empty
	}
	for name, sum := range cache.Tests {
		if name == "" || strings.ContainsRune(name, 0) || len(sum) != 64 {
			return empty
		}
		if _, err := hex.DecodeString(sum); err != nil {
			return empty
		}
	}
	if cache.Tests == nil {
		return empty
	}
	return cache.Tests
}

// saveTestCache merges this run's deltas into the
// cache as it stands now and writes the result
// atomically (the fmt writer): a failed write leaves
// the old cache byte-identical. A symlinked cache
// path is refused, never rewritten through. The
// re-read under the advisory lock is the concurrency
// fix: entries a concurrent run set or evicted while
// this run was testing survive, because only this
// run's own sets/evictions are applied (v3.15.1).
// keep bounds the merged cache to this run's entries
// when it would pass the load cap.
func saveTestCache(path string, sets map[string]string, evicts map[string]bool, keep map[string]bool) error {
	if isSymlink(path) {
		return fmt.Errorf("%s is a symlink; refusing to rewrite its target", path)
	}
	unlock, err := lockCacheFile(path+".lock", cacheLockTimeout)
	if err != nil {
		return err
	}
	defer unlock()
	tests := loadTestCache(path)
	for name := range evicts {
		delete(tests, name)
	}
	for name, sum := range sets {
		tests[name] = sum
	}
	if len(tests) > 4096 {
		bounded := map[string]string{}
		for name := range keep {
			if sum, ok := tests[name]; ok {
				bounded[name] = sum
			}
		}
		tests = bounded
	}
	mode := os.FileMode(0o644)
	if info, err := os.Stat(path); err == nil {
		if !info.Mode().IsRegular() {
			return fmt.Errorf("%s is not a regular file", path)
		}
		mode = info.Mode()
	}
	data, err := json.MarshalIndent(testCache{Version: 1, Grass: version, Tests: tests}, "", "  ")
	if err != nil {
		return err
	}
	data = append(data, '\n')
	return writeFileAtomic(path, data, mode, nil)
}

// hashFileContents streams a regular file through
// sha256 (the grassc binary is too large to load whole
// just to name it). Non-regular files refuse.
func hashFileContents(path string) (string, bool) {
	f, err := openNonblock(path)
	if err != nil {
		return "", false
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || !info.Mode().IsRegular() {
		return "", false
	}
	h := sha256.New()
	if _, err := io.Copy(h, f); err != nil {
		return "", false
	}
	return hex.EncodeToString(h.Sum(nil)), true
}

// cacheInputs names the compile environment a pass
// was decided under, beyond source: both binaries,
// and the environment variables that steer the
// compile (CC links the test binary; GRASS_GRASSC
// picks the compiler). CC is hashed as named and as
// resolved — CC=/bin/false must not hit a pass
// recorded under cc, and a swapped cc binary under
// the same name must not either. Environment state
// is exact: present-empty is not absent (v3.18.1).
// grassc runs CC as given and only defaults to cc
// when CC is absent, so CC=” is a linker failure
// the cache must not mask; the same present/absent
// distinction is kept for every hashed variable,
// even where the consumer treats empty as unset —
// a needless rerun is safe, a masked failure is not.
type cacheInputs struct {
	grassHash  string
	grasscHash string
	cc         string
	grasscEnv  string
	driverEnv  string
}

// driverEnvNames are the environment variables the
// compile/link/run machinery consults beyond CC and
// GRASS_GRASSC (v3.18.1 LOW: they were unhashed, so
// a pass could be reported CACHED under a driver
// environment that would not reproduce it; v3.18.2
// LOW: the first list still missed
// DEPENDENCIES_OUTPUT/SUNPRO_DEPENDENCIES, under
// which gcc writes a dependency file while
// compiling the embedded runtimes and fails the
// link when that path is unwritable — CACHED masked
// it). PATH finds the driver's subtools
// (as/ld/collect2); TMPDIR and HOME place temp
// files and the clang user config; the
// include/library search variables steer gcc/clang
// header and -l resolution; COMPILER_PATH and
// GCC_EXEC_PREFIX steer subtool and specs lookup;
// the dependency-output variables make gcc write
// (and fail on) a side file; CCC_OVERRIDE_OPTIONS
// and the clang config dirs steer clang itself;
// LDEMULATION and GNUTARGET steer ld; the loader
// variables steer how cc, grassc, and the test
// binary load shared libraries; SOURCE_DATE_EPOCH
// steers embedded timestamps; PREFIX and the
// OpenSSL variables steer the HTTP runtime's trust
// anchors; LANG/LANGUAGE/TZ and the LC_ family
// steer driver diagnostics and libc behaviour;
// XDG_CONFIG_HOME places the clang user config;
// SDKROOT and kin steer the Darwin driver/linker;
// the Go runtime variables steer this binary
// itself; GRASS_NO_DEDICATED_STACK is read by
// every compiled Grass program. Make variables
// (CFLAGS and kin) are deliberately absent: the cc
// driver does not read them, so they cannot change
// the outcome. Arbitrary env a test reads itself
// stays the stated --no-cache limit.
//
// An exact-name list alone invites the next missed
// sibling, so the namespaces the machinery owns are
// hashed by prefix too (driverEnvPrefixes): every
// present LD_/DYLD_ loader variable, GCC_/CLANG_/
// CCC_ driver variable, COLLECT_ collect2 variable,
// GLIBC_/MALLOC_ libc variable, OPENSSL_/SSL_
// trust variable, LC_ locale variable, GRASS_
// variable, and the ccache/sccache/distcc wrapper
// variables when CC is such a wrapper. A prefix
// variable appearing, disappearing, or changing
// value changes the hash; absent ones contribute
// nothing, so the common environment hashes stably.
var driverEnvNames = []string{
	"PATH", "TMPDIR", "HOME",
	"CPATH", "C_INCLUDE_PATH", "CPLUS_INCLUDE_PATH",
	"OBJC_INCLUDE_PATH", "OBJCPLUS_INCLUDE_PATH",
	"LIBRARY_PATH", "COMPILER_PATH", "GCC_EXEC_PREFIX",
	"DEPENDENCIES_OUTPUT", "SUNPRO_DEPENDENCIES",
	"CCC_OVERRIDE_OPTIONS",
	"CLANG_CONFIG_FILE_SYSTEM_DIR", "CLANG_CONFIG_FILE_USER_DIR",
	"LDEMULATION", "GNUTARGET",
	"LD_LIBRARY_PATH", "LD_PRELOAD", "LD_AUDIT",
	"DYLD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES",
	"DYLD_FALLBACK_LIBRARY_PATH",
	"SOURCE_DATE_EPOCH", "ZERO_AR_DATE",
	"PREFIX", "SSL_CERT_FILE", "SSL_CERT_DIR",
	"SSLKEYLOGFILE",
	"LANG", "LANGUAGE", "TZ", "XDG_CONFIG_HOME",
	"SDKROOT", "MACOSX_DEPLOYMENT_TARGET",
	"IPHONEOS_DEPLOYMENT_TARGET", "DEVELOPER_DIR",
	"TOOLCHAINS",
	"GODEBUG", "GOTRACEBACK", "GOMEMLIMIT", "GOGC",
	"GOMAXPROCS",
	"GRASS_NO_DEDICATED_STACK",
}

var driverEnvPrefixes = []string{
	"LD_", "DYLD_", "GCC_", "CLANG_", "CCC_",
	"COLLECT_", "GLIBC_", "MALLOC_", "OPENSSL_",
	"SSL_", "LC_", "GRASS_", "CCACHE_", "SCCACHE_",
	"DISTCC_",
}

// envState encodes one variable's exact state:
// absent, or present with its value (empty included).
func envState(name string) string {
	if value, present := os.LookupEnv(name); present {
		return fmt.Sprintf("%s\x00present\x00%d\x00%s\x00", name, len(value), value)
	}
	return name + "\x00absent\x00"
}

func collectCacheInputs() (cacheInputs, bool) {
	var in cacheInputs
	exe, err := os.Executable()
	if err != nil {
		return in, false
	}
	var ok bool
	if in.grassHash, ok = hashFileContents(exe); !ok {
		return in, false
	}
	grassc, err := findGrassc()
	if err != nil {
		return in, false
	}
	if in.grasscHash, ok = hashFileContents(grassc); !ok {
		return in, false
	}
	// CC exactly as grassc sees it: absent defaults to
	// cc, present (even empty) is run as given.
	cc, ccPresent := os.LookupEnv("CC")
	effective := cc
	if !ccPresent {
		effective = "cc"
	}
	in.cc = envState("CC") + "unresolved"
	if resolved, err := exec.LookPath(effective); err == nil {
		sum, ok := hashFileContents(resolved)
		if !ok {
			return in, false
		}
		in.cc = envState("CC") + resolved + "\x00" + sum
	}
	in.grasscEnv = envState("GRASS_GRASSC")
	// Exact names plus every present variable in a
	// machinery-owned namespace (driverEnvPrefixes),
	// deduplicated and sorted so the encoding is
	// deterministic. Present-empty stays distinct
	// from absent for exact names; a prefix variable
	// contributes only while present, so adding or
	// removing one still changes the hash.
	names := map[string]bool{}
	for _, name := range driverEnvNames {
		names[name] = true
	}
	for _, entry := range os.Environ() {
		name, _, _ := strings.Cut(entry, "=")
		for _, prefix := range driverEnvPrefixes {
			if strings.HasPrefix(name, prefix) {
				names[name] = true
				break
			}
		}
	}
	sorted := make([]string, 0, len(names))
	for name := range names {
		sorted = append(sorted, name)
	}
	sort.Strings(sorted)
	var driver strings.Builder
	for _, name := range sorted {
		driver.WriteString(envState(name))
	}
	in.driverEnv = driver.String()
	return in, true
}

// testClosureHash hashes everything that decided a
// pass (see the block comment above). Any failure —
// deps cannot list the closure, a file cannot be read
// — is "no hash": the test runs, the compile reports
// the real error, and the caller evicts any recorded
// pass (v3.15.1: a deps failure used to leave the old
// entry in place, so restoring the source resurrected
// a CACHED pass without a rerun).
func testClosureHash(file, cacheDir string, in cacheInputs, cwd string) (string, bool) {
	files, ok := depsFilesMode(file, true)
	if !ok {
		return "", false
	}
	sort.Strings(files)
	h := sha256.New()
	fmt.Fprintf(h, "grass-test-cache-v4\x00%s\x00%s/%s\x00%s\x00%s\x00%s\x00%s\x00%s\x00%s\x00",
		version, runtime.GOOS, runtime.GOARCH, in.grassHash, in.grasscHash,
		in.cc, in.grasscEnv, in.driverEnv, cwd)
	// The grass.policy beside the test file is a compile
	// input (compile() passes it to grassc when present):
	// absent, present-with-content, and present-but-
	// unreadable are three different states, and only
	// the first two may hash — the third reruns so the
	// compile reports it.
	policyPath := filepath.Join(filepath.Dir(file), "grass.policy")
	if _, err := os.Lstat(policyPath); err == nil {
		data, err := readBoundedRegular(policyPath, 1024*1024)
		if err != nil {
			return "", false
		}
		fmt.Fprintf(h, "policy\x00%d\x00", len(data))
		h.Write(data)
		h.Write([]byte{0})
	} else {
		h.Write([]byte("policy\x00absent\x00"))
	}
	for _, f := range files {
		data, err := readBoundedRegular(f, 32*1024*1024)
		if err != nil {
			return "", false
		}
		name := f
		if r, err := filepath.Rel(cacheDir, f); err == nil {
			name = r
		}
		fmt.Fprintf(h, "%s\x00%d\x00", name, len(data))
		h.Write(data)
		h.Write([]byte{0})
	}
	return hex.EncodeToString(h.Sum(nil)), true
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
// Unchanged passes are skipped via the test cache
// (v3.15, block comment above); --no-cache runs all.
func cmdTest(args []string) int {
	args = parseStyleFlags(args)
	noCache := false
	rest := args[:0]
	for _, a := range args {
		if a == "--no-cache" {
			noCache = true
		} else {
			rest = append(rest, a)
		}
	}
	args = rest
	if len(args) > 1 {
		fmt.Fprint(os.Stderr, "usage: grass test [--no-cache] [file-or-dir]\n")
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
	var rows []treeEntry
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
				rows = append(rows, treeEntry{label: path, warn: true, suffix: "skipped (not a regular file)"})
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
	// Test cache setup (v3.15): the cache lives in the
	// tested directory, or the single file's directory.
	// Any setup failure is "no cache", never a failed
	// run: every test simply runs.
	cacheDir, cachePath := "", ""
	var cache map[string]string
	var inputs cacheInputs
	inputsOK := false
	cwd := ""
	if !noCache {
		base := target
		if !info.IsDir() {
			base = filepath.Dir(target)
		}
		if abs, err := filepath.Abs(base); err == nil {
			if canon, err := filepath.EvalSymlinks(abs); err == nil {
				cacheDir = canon
			}
		}
		if wd, err := os.Getwd(); err == nil {
			if canon, err := filepath.EvalSymlinks(wd); err == nil {
				cwd = canon
			}
		}
		inputs, inputsOK = collectCacheInputs()
		if cacheDir == "" || cwd == "" || !inputsOK {
			cacheDir = ""
		} else {
			cachePath = filepath.Join(cacheDir, testCacheName)
			cache = loadTestCache(cachePath)
		}
	}
	// cacheName is a test's cache key: its path relative
	// to the cache directory, as named (a symlink test
	// keeps its own name; its closure hash still covers
	// the target's content).
	cacheName := func(file string) (string, bool) {
		abs, err := filepath.Abs(file)
		if err != nil {
			return "", false
		}
		rel, err := filepath.Rel(cacheDir, abs)
		if err != nil {
			return "", false
		}
		return rel, true
	}
	dir, err := os.MkdirTemp("", "grass-test-*")
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: could not create temp dir: %v\n", err)
		return 1
	}
	defer os.RemoveAll(dir)
	passed := 0
	cached := 0
	// This run's cache deltas (v3.15.1): merged into
	// the fresh on-disk state at save time, never a
	// write-back of the loaded snapshot.
	sets := map[string]string{}
	evicts := map[string]bool{}
	for i, file := range files {
		name, hash, cacheable := "", "", false
		if cacheDir != "" {
			if n, ok := cacheName(file); ok {
				name = n
				if h, ok := testClosureHash(file, cacheDir, inputs, cwd); ok {
					hash, cacheable = h, true
				} else {
					// Deps/closure failure evicts: the
					// recorded pass no longer describes
					// a test that currently compiles.
					evicts[name] = true
				}
			}
		}
		if cacheable && cache[name] == hash {
			passed++
			cached++
			rows = append(rows, treeEntry{label: file, ok: true, suffix: "cached"})
			if !style.styled() && !style.quiet {
				fmt.Printf("CACHED %s\n", file)
			}
			continue
		}
		out := filepath.Join(dir, fmt.Sprintf("test-%d", i))
		start := time.Now()
		if !compile(file, out, "auto") {
			if name != "" {
				evicts[name] = true
			}
			rows = append(rows, treeEntry{label: file, suffix: "compile failed"})
			if !style.styled() {
				fmt.Printf("FAIL %s (compile)\n", file)
			}
			continue
		}
		ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
		cmd := exec.CommandContext(ctx, out)
		setProcessGroupKill(cmd)
		var buf strings.Builder
		cmd.Stdout = &limitedWriter{w: &buf, left: 64 * 1024}
		cmd.Stderr = cmd.Stdout
		runErr := runGroupCommand(cmd)
		cancel()
		elapsed := fmt.Sprintf("%.2fs", time.Since(start).Seconds())
		if runErr == nil {
			passed++
			if cacheable {
				sets[name] = hash
				delete(evicts, name)
			}
			rows = append(rows, treeEntry{label: file, ok: true, suffix: elapsed})
			if !style.styled() && !style.quiet {
				fmt.Printf("PASS %s\n", file)
			}
			continue
		}
		if name != "" {
			evicts[name] = true
		}
		var details []string
		for _, line := range strings.Split(strings.TrimRight(buf.String(), "\n"), "\n") {
			if line != "" {
				details = append(details, line)
			}
		}
		rows = append(rows, treeEntry{label: file, details: details})
		if !style.styled() {
			fmt.Printf("FAIL %s (%v)\n", file, runErr)
			for _, line := range details {
				fmt.Printf("  %s\n", line)
			}
		}
	}
	if cacheDir != "" && (len(sets) > 0 || len(evicts) > 0) {
		// Entries for tests not in this run are kept (a
		// single-file run must not evict a directory
		// run's passes); keep bounds the merged cache
		// to this run's entries if it passes the load
		// cap (see saveTestCache).
		keep := map[string]bool{}
		for _, file := range files {
			if name, ok := cacheName(file); ok {
				keep[name] = true
			}
		}
		if err := saveTestCache(cachePath, sets, evicts, keep); err != nil {
			fmt.Fprintf(os.Stderr, "grass: warning: could not write test cache %s: %v\n", cachePath, err)
		}
	}
	if style.styled() {
		sort.Slice(rows, func(i, j int) bool { return rows[i].label < rows[j].label })
		summary := fmt.Sprintf("%d/%d passed", passed, len(files))
		if failed := len(files) - passed; failed > 0 {
			summary += fmt.Sprintf(" · %d failed", failed)
		}
		if cached > 0 {
			summary += fmt.Sprintf(" · %d cached", cached)
		}
		if skipped > 0 {
			summary += fmt.Sprintf(" · %d skipped", skipped)
		}
		printTree("grass test", rows, summary)
	} else if !style.quiet {
		if cached > 0 {
			fmt.Printf("%d/%d tests passed (%d cached)\n", passed, len(files), cached)
		} else {
			fmt.Printf("%d/%d tests passed\n", passed, len(files))
		}
	}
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
	extra = parseStyleFlags(extra)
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
	if style.styled() && !style.quiet {
		fmt.Print(sproutHeader(style.color()))
	}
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
	// Global style flags before the command; report
	// commands also accept them in their own arguments.
	for len(args) > 0 && (args[0] == "--pretty" || args[0] == "--quiet") {
		parseStyleFlags(args[:1])
		args = args[1:]
	}
	if len(args) < 1 {
		ignoreBrokenPipe()
		fmt.Fprint(os.Stderr, usageFor(stderrTheme()))
		return 2
	}
	// A closed stdout/stderr pipe must not kill the CLI
	// by SIGPIPE (audit INFO): report commands exit
	// with their normal code instead. Commands that run
	// a user program on the inherited stdout keep the
	// default disposition, which the child inherits —
	// the program's own pipe semantics are its own.
	switch args[0] {
	case "run", "watch", "repl":
	default:
		ignoreBrokenPipe()
	}
	switch args[0] {
	case "run":
		return cmdRun(args[1:])
	case "repl":
		return cmdRepl(args[1:])
	case "watch":
		return cmdWatch(args[1:])
	case "build":
		return cmdBuild(args[1:])
	case "check":
		return cmdCheck(args[1:])
	case "fmt":
		return cmdFmt(args[1:])
	case "test":
		return cmdTest(args[1:])
	case "lock":
		return cmdLock(args[1:])
	case "verify":
		return cmdVerify(args[1:])
	case "add":
		return cmdAdd(args[1:])
	case "list":
		return cmdList(args[1:])
	case "verify-contract":
		return cmdVerifyContract(args[1:])
	case "lsp":
		return cmdLSP(args[1:])
	case "doc":
		return cmdDoc(args[1:])
	case "version":
		return cmdVersion(args[1:])
	case "-h", "--help", "help":
		if len(args) > 1 {
			fmt.Fprintf(os.Stderr, "grass: '%s' takes no arguments (got %q)\n\n%s", args[0], args[1], usageFor(stderrTheme()))
			return 2
		}
		fmt.Print(usageStyled())
		return 0
	default:
		fmt.Fprintf(os.Stderr, "grass: unknown command %q\n\n%s", args[0], usageFor(stderrTheme()))
		return 2
	}
}
