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
	"bufio"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"syscall"
)

const version = "1.0.6"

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

// decision is one ownership trade-off grassc met (v0.7). Chosen is
// nil when interactive mode left it for this CLI to ask about.
type decision struct {
	Kind   string  `json:"kind"`
	Line   int     `json:"line"`
	Column int     `json:"column"`
	Chosen *string `json:"chosen"`
	Source string  `json:"source"`
}

func usage() string {
	return `grass ` + version + ` — Grass toolchain

Usage:
  grass run <file.grass>            compile and run the program
  grass build <file.grass> [-o out] compile to a native executable
  grass check <file.grass>          check only, do not leave a binary behind
  grass fmt [--check] <file.grass>   format a source file in place
  grass version                      show versions of grass and grassc

Ownership trade-offs (v0.7): --interactive asks and records the
answer in grass.policy next to the source; --strict refuses to
assume without a policy. Default (auto) chooses safely and says so.

Grammar sketch (full grammar in README):
  fn square(x) => x * x     // a function: no types, body is one expression
  fn main() {
      x := 40 + 2            // declare mutable (64-bit integer)
      let y = 7              // declare immutable
      print(square(x))       // call a function, print its result
      if x >= 42 {
          print("yes")
      } else {
          print("no")
      }
      s := if x == 42 { "ok" } else { "meh" }  // if as a value
      a := [5, 2, 8]         // an array (heap-allocated, bounds-checked)
      print(a[0] + len(a))  // index and measure it
      while x > 0 { x = x - 1 }  // '=' assigns to a mutable variable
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
// success) plus any ownership decisions it met.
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

// askAmbiguousOwnership runs the dialogue for one undecided
// trade-off and records the answer in grass.policy. Returns false
// when no answer could be read (EOF): the caller then compiles
// with the safe default for this run only, recording nothing.
func askAmbiguousOwnership(input string, d decision, policyPath string) (bool, string) {
	fmt.Fprintf(os.Stderr, "grass: We found an ownership trade-off at %s:%d.\n", input, d.Line)
	fmt.Fprintln(os.Stderr, "This 'if' value is owned on one branch and borrowed on the other.")
	fmt.Fprintln(os.Stderr, "How should we handle this?")
	fmt.Fprintln(os.Stderr, "")
	fmt.Fprintln(os.Stderr, "[1] Flexible")
	fmt.Fprintln(os.Stderr, "    Copy the borrowed branch when its type is proven; the")
	fmt.Fprintln(os.Stderr, "    result is then fully owned. When the type is not proven")
	fmt.Fprintln(os.Stderr, "    (polymorphic code), this falls back to Lightweight and")
	fmt.Fprintln(os.Stderr, "    the compiler reports the strategy that actually ran.")
	fmt.Fprintln(os.Stderr, "    Costs a copy each time this runs.")
	fmt.Fprintln(os.Stderr, "")
	fmt.Fprintln(os.Stderr, "[2] Lightweight")
	fmt.Fprintln(os.Stderr, "    Treat it as borrowed. No copy, no sharing restriction.")
	fmt.Fprintln(os.Stderr, "    The owned branch may leak instead of being freed.")
	fmt.Fprintln(os.Stderr, "")
	fmt.Fprintln(os.Stderr, "[3] Fast")
	fmt.Fprintln(os.Stderr, "    Reject it. Restructure the code; no hidden cost.")
	fmt.Fprintln(os.Stderr, "")
	fmt.Fprint(os.Stderr, "Your choice [2]: ")
	reader := bufio.NewReader(os.Stdin)
	line, err := reader.ReadString('\n')
	if err != nil && strings.TrimSpace(line) == "" {
		fmt.Fprintln(os.Stderr, "grass: no answer read; using Lightweight for this run only.")
		return false, ""
	}
	var strategy string
	switch strings.TrimSpace(line) {
	case "", "2":
		strategy = "leak"
	case "1":
		strategy = "clone"
	case "3":
		strategy = "reject"
	default:
		fmt.Fprintf(os.Stderr, "grass: %q is not 1, 2 or 3; using Lightweight for this run only.\n", strings.TrimSpace(line))
		return false, ""
	}
	// Record the answer as project policy, replacing any old value.
	var kept []string
	if existing, err := os.ReadFile(policyPath); err == nil {
		for _, l := range strings.Split(string(existing), "\n") {
			if strings.HasPrefix(strings.TrimSpace(l), "ambiguous-ownership") {
				continue
			}
			if strings.TrimSpace(l) != "" {
				kept = append(kept, l)
			}
		}
	}
	kept = append(kept, fmt.Sprintf("ambiguous-ownership = %q", strategy))
	if err := os.WriteFile(policyPath, []byte(strings.Join(kept, "\n")+"\n"), 0o644); err != nil {
		fmt.Fprintf(os.Stderr, "grass: could not write %s: %v\n", policyPath, err)
		return false, ""
	}
	fmt.Fprintf(os.Stderr, "grass: recorded ambiguous-ownership = %q in %s\n", strategy, policyPath)
	return true, strategy
}

// printDiagnostics renders diagnostics the way a human reads them,
// with the offending source line and a caret under the column (v0.10).
func printDiagnostics(diags []diagnostic) {
	for _, d := range diags {
		if d.Line > 0 {
			fmt.Fprintf(os.Stderr, "%s:%d:%d: error: %s\n", d.File, d.Line, d.Column, d.Message)
			if src, err := os.ReadFile(d.File); err == nil {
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

func cmdFmt(args []string) int {
	check := false
	var files []string
	for _, a := range args {
		if a == "--check" {
			check = true
		} else {
			files = append(files, a)
		}
	}
	if len(files) != 1 {
		fmt.Fprint(os.Stderr, "usage: grass fmt [--check] <file.grass>\n")
		return 2
	}
	if info, err := os.Lstat(files[0]); err == nil && info.Mode()&os.ModeSymlink != 0 && !check {
		fmt.Fprintf(os.Stderr, "grass: %s is a symlink; refusing to rewrite its target (format the real file)\n", files[0])
		return 1
	}
	src, err := os.ReadFile(files[0])
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 1
	}
	formatted := formatGrass(string(src))
	if check {
		if formatted != string(src) {
			fmt.Fprintf(os.Stderr, "grass: %s is not formatted (run: grass fmt %s)\n", files[0], files[0])
			return 1
		}
		return 0
	}
	if err := os.WriteFile(files[0], []byte(formatted), 0o644); err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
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
// recordedStrategy reads ambiguous-ownership from grass.policy,
// or "" when absent/unreadable (grassc reports policy errors).
func recordedStrategy(policyPath string) string {
	data, err := os.ReadFile(policyPath)
	if err != nil {
		return ""
	}
	for _, l := range strings.Split(string(data), "\n") {
		l = strings.TrimSpace(strings.Split(l, "#")[0])
		if strings.HasPrefix(l, "ambiguous-ownership") {
			parts := strings.SplitN(l, "=", 2)
			if len(parts) == 2 {
				return strings.Trim(strings.TrimSpace(parts[1]), "\"")
			}
		}
	}
	return ""
}

// reportDecision prints one ownership decision honestly, per
// kind (audit SEC8-2/SEC8-3/SA8-4): declared-leak guidance must
// not claim a policy setting can change it, boundary clones are
// announced as aliasing changes, and a clone policy downgraded
// to leak is disclosed on every run, not only the interactive
// recompile. Only ambiguous-ownership can be a downgrade.
func reportDecision(input string, d decision, recorded string) {
	if d.Chosen == nil {
		return
	}
	switch d.Kind {
	case "declared-leak":
		fmt.Fprintf(os.Stderr,
			"grass: %s:%d: declared-leak — the type is not proven here, so this container leaks instead of being freed (safe; no policy setting changes this).\n",
			input, d.Line)
	case "boundary-clone":
		fmt.Fprintf(os.Stderr,
			"grass: %s:%d: boundary-clone — value deep-copied at an ownership boundary so it can be freed safely; writes through the copy do not alias the original.\n",
			input, d.Line)
	case "ambiguous-ownership":
		if recorded != "" && *d.Chosen != recorded {
			fmt.Fprintf(os.Stderr,
				"grass: %s:%d: %s — recorded %q, but the type is not proven here, so %q actually ran (safe; may leak).\n",
				input, d.Line, d.Kind, recorded, *d.Chosen)
		} else if d.Source == "auto" {
			fmt.Fprintf(os.Stderr,
				"grass: %s:%d: %s — auto chose %s (safe; may leak, never unsafe). Run with --interactive to choose, or set grass.policy.\n",
				input, d.Line, d.Kind, *d.Chosen)
		}
	default:
		if d.Source == "auto" {
			fmt.Fprintf(os.Stderr,
				"grass: %s:%d: %s — auto chose %s (safe; may leak, never unsafe).\n",
				input, d.Line, d.Kind, *d.Chosen)
		}
	}
}

func compile(input, output, mode string) bool {
	policyPath := filepath.Join(filepath.Dir(input), "grass.policy")
	answer := ""
	for attempt := 0; attempt < 2; attempt++ {
		diags, decisions := runGrassc(input, output, mode, policyPath)
		if diags != nil {
			printDiagnostics(diags)
			if attempt == 1 {
				// The recorded answer (e.g. reject) failed the
				// recompile: do not leave attempt 0's binary,
				// built with the rejected strategy, at the
				// output path (audit L-C).
				os.Remove(output)
			}
			return false
		}
		// Audit SEC9-6: ask first, report after. Reporting
		// attempt 0's notes and then recompiling duplicated
		// them; returning early on EOF suppressed the notes
		// after the undecided decision. Now: if an answer is
		// recorded, recompile and report only attempt 1; on
		// EOF/invalid, report every decided note exactly once.
		answered := false
		if mode == "interactive" && attempt == 0 {
			for _, d := range decisions {
				if d.Chosen == nil {
					if ok, strategy := askAmbiguousOwnership(input, d, policyPath); ok {
						answered = true
						answer = strategy
					}
					break
				}
			}
		}
		if answered {
			continue
		}
		for _, d := range decisions {
			if d.Chosen != nil {
				recorded := answer
				if recorded == "" {
					recorded = recordedStrategy(policyPath)
				}
				reportDecision(input, d, recorded)
			}
		}
		return true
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
	fmt.Printf("Built %s\n", output)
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
	fmt.Printf("OK: %s compiles\n", input)
	return 0
}

func cmdVersion(extra []string) int {
	// `version` takes no arguments. It used to silently ignore them,
	// so `grass version --typo` printed versions and exited 0 as if
	// everything were fine (audit I1). run/build/check already reject
	// wrong arg counts; version was the only command that didn't.
	if len(extra) > 0 {
		fmt.Fprintf(os.Stderr, "grass: 'version' takes no arguments (got %q)\n\n%s", extra[0], usage())
		return 2
	}
	fmt.Printf("grass %s\n", version)
	if grassc, err := findGrassc(); err == nil {
		out, err := exec.Command(grassc, "--version").Output()
		if err == nil {
			fmt.Printf("%s", out)
			return 0
		}
		fmt.Printf("grassc: found at %s but --version failed: %v\n", grassc, err)
		return 0
	}
	fmt.Println("grassc: not found (run `cargo build --release` in compiler/)")
	return 0
}

// main is the ONLY place that calls os.Exit. Every command returns its
// exit code instead, so deferred cleanup in the commands always runs.
func main() {
	os.Exit(run(os.Args[1:]))
}

func run(args []string) int {
	if len(args) < 1 {
		fmt.Fprint(os.Stderr, usage())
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
	case "version":
		return cmdVersion(args[1:])
	case "-h", "--help", "help":
		if len(args) > 1 {
			fmt.Fprintf(os.Stderr, "grass: '%s' takes no arguments (got %q)\n\n%s", args[0], args[1], usage())
			return 2
		}
		fmt.Print(usage())
		return 0
	default:
		fmt.Fprintf(os.Stderr, "grass: unknown command %q\n\n%s", args[0], usage())
		return 2
	}
}
