//go:build linux || android

package main

import (
	"os"
	"syscall"
)

// fileWritable reports whether the permission class
// that applies to this process (owner if euid owns the
// file, else group if egid/groups match, else other)
// grants write. Checking the owner write bit alone
// (v3.13) both refused files writable through
// group/other and allowed files whose owner bit was
// set for someone else (v3.13.1 CP8 LOW). The class
// bits are read directly instead of access(2) so a
// root process does not silently bypass a read-only
// file: read-only stays read-only, fail-closed. ACLs
// beyond the class bits are not consulted.
func fileWritable(path string) bool {
	info, err := os.Stat(path)
	if err != nil {
		return false
	}
	st, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return info.Mode().Perm()&0o222 != 0
	}
	perm := info.Mode().Perm()
	switch {
	case os.Geteuid() == int(st.Uid):
		return perm&0o200 != 0
	case os.Getegid() == int(st.Gid):
		return perm&0o020 != 0
	default:
		if groups, err := os.Getgroups(); err == nil {
			for _, g := range groups {
				if g == int(st.Gid) {
					return perm&0o020 != 0
				}
			}
		}
		return perm&0o002 != 0
	}
}
