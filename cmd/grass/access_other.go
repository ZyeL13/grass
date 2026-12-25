//go:build !linux && !android

package main

import "os"

// fileWritable fallback: any write bit set. The
// supported platforms (linux/android) evaluate the
// applicable permission class exactly.
func fileWritable(path string) bool {
	info, err := os.Stat(path)
	return err == nil && info.Mode().Perm()&0o222 != 0
}
