//go:build linux || android

package main

import (
	"errors"
	"fmt"
	"os"
	"syscall"
	"time"
)

// lockCacheFile takes an advisory exclusive flock for
// the test-cache merge (v3.15.1): concurrent grass
// test runs serialize their re-read+apply+write, so
// no run's deltas are lost or resurrect another's
// evictions. The lock file itself is left behind
// (empty); deleting it while held would break the
// lock, so it is never unlinked.
//
// The wait is bounded (v3.18.1 LOW): LOCK_EX alone
// blocked forever behind a stuck or hostile holder,
// hanging a test run whose tests had all finished.
// Poll with LOCK_NB until the deadline, then give
// up — the caller warns and skips the cache update,
// which is always safe for an optimization.
func lockCacheFile(path string, timeout time.Duration) (func(), error) {
	f, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR, 0o644)
	if err != nil {
		return nil, err
	}
	deadline := time.Now().Add(timeout)
	for {
		err := syscall.Flock(int(f.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			return func() {
				syscall.Flock(int(f.Fd()), syscall.LOCK_UN)
				f.Close()
			}, nil
		}
		if !errors.Is(err, syscall.EWOULDBLOCK) {
			f.Close()
			return nil, err
		}
		if !time.Now().Before(deadline) {
			f.Close()
			return nil, fmt.Errorf("timed out after %s waiting for test cache lock %s (another grass test run may be holding it); cache not updated", timeout, path)
		}
		time.Sleep(10 * time.Millisecond)
	}
}
