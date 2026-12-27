//go:build !linux && !android

package main

import (
	"os"
	"os/exec"
	"syscall"
)

// Watch process-group fallback (v3.22) for platforms without the
// Linux/Android shape: no process group is created and stopping
// signals only the program itself, so children it spawned with
// exec() may survive a rerun. The supported platforms
// (Linux, Termux/Android) use watch_proc_linux.go and stop the
// whole group.
func setProcessGroup(cmd *exec.Cmd) {}

func killProcessGroup(pid int, sig os.Signal) error {
	proc, err := os.FindProcess(pid)
	if err != nil {
		return err
	}
	return proc.Signal(sig)
}

// processGroupAlive on the fallback shape can only see
// the leader itself; children are out of reach here, as
// stated above.
func processGroupAlive(pid int) bool {
	proc, err := os.FindProcess(pid)
	if err != nil {
		return false
	}
	return proc.Signal(syscall.Signal(0)) == nil
}
