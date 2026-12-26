//go:build linux || android

package main

import (
	"path/filepath"
	"strings"
	"testing"
	"time"
)

// TestCacheLockTimeout — v3.18.1 LOW: the test-cache
// advisory lock wait is bounded. A holder that never
// releases must cost a named timeout error, not a
// hung grass test run; once released, the lock is
// acquirable again.
func TestCacheLockTimeout(t *testing.T) {
	path := filepath.Join(t.TempDir(), ".grass-test-cache.json.lock")
	unlock, err := lockCacheFile(path, time.Second)
	if err != nil {
		t.Fatalf("first lock: %v", err)
	}
	start := time.Now()
	_, err = lockCacheFile(path, 100*time.Millisecond)
	elapsed := time.Since(start)
	if err == nil || !strings.Contains(err.Error(), "timed out") {
		t.Fatalf("second lock err=%v, want named timeout", err)
	}
	if elapsed < 100*time.Millisecond || elapsed > 2*time.Second {
		t.Fatalf("timeout after %s, want ~100ms bounded wait", elapsed)
	}
	unlock()
	unlock, err = lockCacheFile(path, time.Second)
	if err != nil {
		t.Fatalf("lock after release: %v", err)
	}
	unlock()
}
