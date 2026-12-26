//go:build !linux && !android

package main

import "time"

// lockCacheFile is a no-op off Linux/Android: the
// merge still re-reads before applying deltas, which
// narrows the race to the write itself; only the
// serialization is missing, so the bounded wait
// (v3.18.1) has nothing to bound. Grass targets
// Termux first, where flock exists.
func lockCacheFile(path string, timeout time.Duration) (func(), error) {
	return func() {}, nil
}
