//go:build !linux && !android

package main

import "os"

// openNonblock fallback: plain open; the regular-file
// check in readBoundedRegular still applies after open.
func openNonblock(path string) (*os.File, error) {
	return os.Open(path)
}
