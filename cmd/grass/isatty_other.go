//go:build !linux && !android

package main

import "os"

// isTTY fallback for platforms without the TCGETS path:
// character device approximation (v3.3.1).
func isTTY(f *os.File) bool {
	info, err := f.Stat()
	return err == nil && info.Mode()&os.ModeCharDevice != 0
}
