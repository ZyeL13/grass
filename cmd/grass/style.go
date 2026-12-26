package main

// Terminal style (v3.14): tree + sprout, the user-chosen
// spec of 2026-12-26. The tree is the CLI's visual
// language for report commands (test, fmt, lock, verify,
// build, check); the sprout header is identity, shown
// once per invocation, never inside program output —
// `grass run` prints nothing of its own, styled or not.
//
// Invariants, in the order an auditor checks them:
//  1. Piped output is byte-identical to the plain output
//     unless --pretty forces the styled form. --pretty
//     forces tree + sprout even piped, but never ANSI
//     color into a pipe: color stays TTY-only.
//  2. Exit codes are unchanged by styling; every command
//     computes its result exactly as before and only the
//     rendering differs.
//  3. --quiet suppresses the header and the summary and
//     keeps failures (passing entries go too).
//  4. Styling writes only to stdout. Errors keep their
//     current channel: every stderr line a command prints
//     today is printed byte-identically in styled mode
//     too; the tree is the stdout report, not a move.
//  5. 🌱 is double-width: the header is a fixed literal
//     layout, never padded by rune count. Tree glyphs
//     (├─ └─ │) are single-width box drawing.
//
// Color: ANSI basics per spec — ✓ green (32), ✗ red
// (31), warning yellow (33), paths and tree glyphs dim
// (2), command name bold (1), sprout green, tagline dim.
// NO_COLOR (presence, any value) keeps the sprout and
// tree and drops color; TERM=dumb drops the header (and
// color) — dumb wins over --pretty for the header, so
// --pretty on a dumb terminal renders the tree alone
// (v3.14 audit LOW: precedence was ambiguous). Plain
// text stays fully readable:
// ✓/✗ carry the meaning without color.

import (
	"fmt"
	"os"
	"strings"
)

// styleOpts is the invocation's rendering choice, set by
// run() from --pretty/--quiet (global, before the
// command, or anywhere in a report command's arguments).
type styleOpts struct {
	pretty bool // force styled form even when piped
	quiet  bool // suppress header + summary, keep failures
}

var style styleOpts

// styled reports whether the tree form renders: forced by
// --pretty, or stdout is a TTY and TERM is not dumb.
// NO_COLOR does not unstyle; it only drops color.
func (s styleOpts) styled() bool {
	if s.pretty {
		return true
	}
	if term, _ := os.LookupEnv("TERM"); term == "dumb" {
		return false
	}
	return isTTY(os.Stdout)
}

// color reports whether ANSI color renders: TTY only
// (never into a pipe, --pretty included), NO_COLOR and
// TERM=dumb win. Same policy as theme.colorEnabled.
func (s styleOpts) color() bool {
	return colorEnabled(isTTY(os.Stdout), os.LookupEnv)
}

// parseStyleFlags extracts --pretty/--quiet from args,
// recording them in the invocation style. Report
// commands call it on their arguments; run() calls it on
// the leading global flags.
func parseStyleFlags(args []string) []string {
	var rest []string
	for _, a := range args {
		switch a {
		case "--pretty":
			style.pretty = true
		case "--quiet":
			style.quiet = true
		default:
			rest = append(rest, a)
		}
	}
	return rest
}

// ansi wraps s in one basic SGR code when color is on.
func ansi(on bool, code, s string) string {
	if !on {
		return s
	}
	return "\x1b[" + code + "m" + s + "\x1b[0m"
}

// sproutHeader is the identity frame, one per styled
// invocation, followed by a blank line. Fixed literal
// layout: the sprout is double-width and the alignment
// below already accounts for it — do not pad by rune
// count.
func sproutHeader(color bool) string {
	sprout := ansi(color, "32", "🌱")
	return "  \\ | /\n" +
		" -- " + sprout + " --  " + ansi(color, "1", "grass") +
		" " + version + "\n" +
		"  / | \\   " + ansi(color, "2", "growing something reliable") +
		"\n\n"
}

// treeEntry is one report row: a label (usually a path),
// pass/fail, an optional suffix (duration, status word),
// and detail lines shown under it, two levels max.
type treeEntry struct {
	label   string
	ok      bool
	warn    bool
	suffix  string
	details []string
}

// renderTree renders title + entries + optional summary
// in the styled form. Quiet keeps only failing entries
// and drops header and summary; with no failures left it
// renders nothing. Callers print the result to stdout
// only when style.styled(); plain rendering stays in
// each command, byte-identical to before.
func renderTree(title string, entries []treeEntry, summary string) string {
	shown := entries
	if style.quiet {
		shown = nil
		for _, e := range entries {
			if !e.ok {
				shown = append(shown, e)
			}
		}
		if len(shown) == 0 {
			return ""
		}
	}
	color := style.color()
	var b strings.Builder
	if term, _ := os.LookupEnv("TERM"); !style.quiet && term != "dumb" {
		b.WriteString(sproutHeader(color))
	}
	b.WriteString(ansi(color, "1", title) + "\n")
	for i, e := range shown {
		last := i == len(shown)-1
		branch, cont := "├─", "│  "
		if last {
			branch, cont = "└─", "   "
		}
		mark := ansi(color, "32", "✓")
		if e.warn {
			mark = ansi(color, "33", "!")
		} else if !e.ok {
			mark = ansi(color, "31", "✗")
		}
		b.WriteString(ansi(color, "2", branch) + " " +
			ansi(color, "2", e.label) + " " + mark)
		if e.suffix != "" {
			b.WriteString(" " + e.suffix)
		}
		b.WriteString("\n")
		for j, d := range e.details {
			if j == 0 {
				b.WriteString(ansi(color, "2", cont+"└─") + " " + d + "\n")
			} else {
				b.WriteString(cont + "   " + d + "\n")
			}
		}
	}
	if summary != "" && !style.quiet {
		b.WriteString("\n" + summary + "\n")
	}
	return b.String()
}

// printTree renders to stdout when styled; a no-op in
// plain mode, where the caller prints the legacy lines.
func printTree(title string, entries []treeEntry, summary string) {
	if style.styled() {
		fmt.Print(renderTree(title, entries, summary))
	}
}
