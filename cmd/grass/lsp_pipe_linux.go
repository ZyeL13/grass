//go:build linux || android

package main

import (
	"os/signal"
	"syscall"
)

// ignoreBrokenPipe keeps a dead pipe from killing the
// CLI with SIGPIPE: Go raises SIGPIPE on writes to a
// broken stdout/stderr pipe, which would end the
// process by signal instead of its exit code (the LSP
// lifecycle code, a usage error's 2, a report's 0).
// With the signal ignored, writes return EPIPE and
// the command exits cleanly. run() applies it to every
// command except those running a user program on the
// inherited stdout, whose pipe semantics are its own.
func ignoreBrokenPipe() {
	signal.Ignore(syscall.SIGPIPE)
}
