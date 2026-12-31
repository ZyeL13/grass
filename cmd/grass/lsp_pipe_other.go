//go:build !linux && !android

package main

// ignoreBrokenPipe is a no-op off Linux/Android: the
// SIGPIPE-on-stdout death it guards against is a Unix
// pipe behaviour, and runLSP's write-error path still
// ends the server cleanly when a write fails.
func ignoreBrokenPipe() {}
