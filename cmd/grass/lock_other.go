//go:build !linux && !android

package main

// lockCacheFile is a no-op off Linux/Android: the
// merge still re-reads before applying deltas, which
// narrows the race to the write itself; only the
// serialization is missing. Grass targets Termux
// first, where flock exists.
func lockCacheFile(path string) (func(), error) {
	return func() {}, nil
}
