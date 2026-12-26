//go:build linux || android

package main

import (
	"os"
	"syscall"
)

// lockCacheFile takes an advisory exclusive flock for
// the test-cache merge (v3.15.1): concurrent grass
// test runs serialize their re-read+apply+write, so
// no run's deltas are lost or resurrect another's
// evictions. The lock file itself is left behind
// (empty); deleting it while held would break the
// lock, so it is never unlinked.
func lockCacheFile(path string) (func(), error) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o644)
	if err != nil {
		return nil, err
	}
	if err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX); err != nil {
		f.Close()
		return nil, err
	}
	return func() {
		syscall.Flock(int(f.Fd()), syscall.LOCK_UN)
		f.Close()
	}, nil
}
