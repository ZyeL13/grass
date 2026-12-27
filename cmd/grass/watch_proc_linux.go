//go:build linux || android

package main

import (
	"os"
	"os/exec"
	"syscall"
)

// Watch process groups (v3.22): the watched program runs in its
// own process group so stopping it reaches children it spawned
// with exec(), not just the program itself. It also keeps the
// terminal's Ctrl-C aimed at watch alone; watch forwards the stop
// explicitly. Linux and Termux/Android share this shape.
func setProcessGroup(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
}

// killProcessGroup signals the whole group (negative pid). A
// group that already exited reports ESRCH; callers ignore it —
// the Done channel is the authority on whether the program ended.
func killProcessGroup(pid int, sig os.Signal) error {
	if s, ok := sig.(syscall.Signal); ok {
		return syscall.Kill(-pid, s)
	}
	proc, err := os.FindProcess(pid)
	if err != nil {
		return err
	}
	return proc.Signal(sig)
}
