//go:build linux || android

package main

import (
	"os"
	"syscall"
	"unsafe"
)

// isTTY reports whether f is a terminal (v3.3.1). A character
// device is not enough: /dev/null is one too, and coloring it
// would be wrong. TCGETS succeeds only on a tty.
func isTTY(f *os.File) bool {
	var termios [64]byte
	_, _, errno := syscall.Syscall(syscall.SYS_IOCTL, f.Fd(),
		uintptr(0x5401), uintptr(unsafe.Pointer(&termios[0])))
	return errno == 0
}
