//go:build linux || android

package main

import (
	"os"
	"syscall"
)

// openNonblock opens read-only with O_NONBLOCK so a FIFO
// cannot hang the open before the regular-file check
// (v3.8.1, same shape as the C runtime read_file).
func openNonblock(path string) (*os.File, error) {
	return os.OpenFile(path, os.O_RDONLY|syscall.O_NONBLOCK, 0)
}
