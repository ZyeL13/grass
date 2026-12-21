//go:build linux || android

package main

import (
	"fmt"
	"os"
	"syscall"
	"testing"
	"unsafe"
)

// TestIsTTYPTY (v3.3.1): a pty slave is a tty, /dev/null is a
// character device but not a tty (the old ModeCharDevice check
// colored it), and a regular file is neither.
func TestIsTTYPTY(t *testing.T) {
	master, err := os.OpenFile("/dev/ptmx", os.O_RDWR, 0)
	if err != nil {
		t.Fatalf("no ptmx: %v", err)
	}
	defer master.Close()
	var ptn uint
	_, _, errno := syscall.Syscall(syscall.SYS_IOCTL, master.Fd(),
		uintptr(0x80045430), uintptr(unsafe.Pointer(&ptn))) // TIOCGPTN
	if errno != 0 {
		t.Fatalf("TIOCGPTN: %v", errno)
	}
	unlock := 0
	_, _, errno = syscall.Syscall(syscall.SYS_IOCTL, master.Fd(),
		uintptr(0x40045431), uintptr(unsafe.Pointer(&unlock))) // TIOCSPTLCK
	if errno != 0 {
		t.Fatalf("TIOCSPTLCK: %v", errno)
	}
	slave, err := os.OpenFile(fmt.Sprintf("/dev/pts/%d", ptn), os.O_RDWR, 0)
	if err != nil {
		t.Fatalf("open pts: %v", err)
	}
	defer slave.Close()
	if !isTTY(slave) {
		t.Errorf("pty slave: isTTY = false, want true")
	}
	null, err := os.OpenFile(os.DevNull, os.O_RDWR, 0)
	if err != nil {
		t.Fatal(err)
	}
	defer null.Close()
	if isTTY(null) {
		t.Errorf("/dev/null: isTTY = true, want false")
	}
	f, err := os.CreateTemp(t.TempDir(), "plain")
	if err != nil {
		t.Fatal(err)
	}
	defer f.Close()
	if isTTY(f) {
		t.Errorf("regular file: isTTY = true, want false")
	}
}
