package main

// The Grass terminal identity (v3.1.0): calm, precise,
// trustworthy. One wordmark ("grass."), one rule, one palette,
// shared by this CLI, scripts/build-termux.sh and
// scripts/test.sh (the scripts carry the same values in shell).
//
// Palette: deep forest #111B16 (brand background; never forced
// on the user's terminal), grass green #8FCB91, soft sage
// #B6D9A5, muted gray #819887, soft red #E08A8A for failure.
//
// Color is decoration only, never information: it appears only
// on a tty, honors NO_COLOR (presence, any value) and
// TERM=dumb, and piped or redirected output is byte-identical
// plain text with the same meaning. Diagnostics and program
// output are never colored at all.

import (
	"os"
	"strings"
)

// rule is the identity rule under the wordmark. Plain hyphens,
// 36 cells: readable at 360px Termux width, safe in any font.
const rule = "------------------------------------"

type theme struct {
	enabled bool
}

// colorEnabled is the whole policy, pure for tests: tty only,
// NO_COLOR wins, TERM=dumb wins.
func colorEnabled(isTTY bool, lookup func(string) (string, bool)) bool {
	if !isTTY {
		return false
	}
	if _, ok := lookup("NO_COLOR"); ok {
		return false
	}
	if term, _ := lookup("TERM"); term == "dumb" {
		return false
	}
	return true
}

func themeFor(f *os.File) theme {
	info, err := f.Stat()
	if err != nil {
		return theme{}
	}
	return theme{enabled: colorEnabled(
		info.Mode()&os.ModeCharDevice != 0, os.LookupEnv)}
}

func stdoutTheme() theme { return themeFor(os.Stdout) }
func stderrTheme() theme { return themeFor(os.Stderr) }

// paint wraps s in a truecolor foreground. Disabled theme
// returns s untouched, so plain output never carries escapes.
func (t theme) paint(rgb, s string) string {
	if !t.enabled {
		return s
	}
	return "\x1b[38;2;" + rgb + "m" + s + "\x1b[0m"
}

func (t theme) wordmark(s string) string { // grass green #8FCB91, bold
	if !t.enabled {
		return s
	}
	return "\x1b[1;38;2;143;203;145m" + s + "\x1b[0m"
}

func (t theme) sage(s string) string  { return t.paint("182;217;165", s) } // #B6D9A5
func (t theme) muted(s string) string { return t.paint("129;152;135", s) } // #819887
func (t theme) pass(s string) string  { return t.paint("143;203;145", s) } // #8FCB91
func (t theme) fail(s string) string  { return t.paint("224;138;138", s) } // #E08A8A

// identity is the welcome frame: wordmark, rule, tagline.
// Used by help/usage only; run/build/check stay minimal so
// identity never pollutes program output.
func (t theme) identity() string {
	var b strings.Builder
	b.WriteString(t.wordmark("grass.") + "\n")
	b.WriteString("Native toolchain v" + version + "\n")
	b.WriteString(t.muted(rule) + "\n")
	b.WriteString(t.sage("Memory safe. Developer sane.") + "\n")
	b.WriteString(t.sage("Touch grass.") + "\n")
	return b.String()
}
