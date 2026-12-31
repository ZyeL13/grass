//go:build linux || android

package main

import (
	"os/signal"
	"syscall"
)

// ignoreBrokenPipe keeps a dead LSP client from killing
// the server with SIGPIPE: Go raises SIGPIPE on writes
// to a broken stdout pipe, which would end the process
// by signal instead of the lifecycle exit code. With
// the signal ignored, the write returns EPIPE and
// runLSP exits cleanly on its write-error path.
func ignoreBrokenPipe() {
	signal.Ignore(syscall.SIGPIPE)
}
