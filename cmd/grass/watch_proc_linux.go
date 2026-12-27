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
// group that already exited reports ESRCH; callers ignore it.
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

// processGroupAlive reports whether any process still sits
// in the group led by pid (v3.25.2 MEDIUM): the leader
// exiting is not the group being gone — a depth-2
// grandchild that traps SIGTERM outlives both, and only a
// group probe sees it. Signal 0 to the negative pid is
// that probe; EPERM means a member exists we may not
// signal. A zombie member counts until its parent (or
// init, once orphaned) reaps it, which is prompt; the
// bounded waits in terminateProcessGroup cover the rest.
func processGroupAlive(pid int) bool {
	err := syscall.Kill(-pid, 0)
	return err == nil || err == syscall.EPERM
}
