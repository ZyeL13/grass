package main

// Local-first package registry (v3.19, BUILD-REPORT
// §81). A registry is a local directory holding a
// registry.json index plus the .grass files it names:
//
//	{"version":1,"packages":[
//	  {"name":"math","version":"1.0.0",
//	   "path":"math-1.0.0/math.grass",
//	   "sha256":"<hex of the file>"}]}
//
// `grass list` reads the index; `grass add
// name@version [entry.grass]` resolves the exact
// name@version against it, verifies the file's sha256
// against the index, and pins name, version, path
// (relative to the lock directory) and sha256 in
// grass.lock (lockfile version 2). Source then imports
// by name — `import "math"` or `import "math@1.0.0"` —
// and grassc resolves only through that pin, verifying
// the hash before merging the file. There is no
// network path: a URL registry is rejected, and
// --fetch is parsed only to be rejected clearly, so
// no invocation can fetch by accident or by flag.
// Versions are exact (x.y.z, optional -pre/+build);
// there are no ranges and no "latest" to drift.

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"sort"
	"strings"
)

// packagePin is one registry package pinned in
// grass.lock. Path is relative to the lock directory
// (absolute only when no relative path exists), so a
// project plus its local registry can move as a tree.
type packagePin struct {
	Name    string `json:"name"`
	Version string `json:"version"`
	Path    string `json:"path"`
	SHA256  string `json:"sha256"`
	Bytes   int64  `json:"bytes"`
}

type registryEntry struct {
	Name    string `json:"name"`
	Version string `json:"version"`
	Path    string `json:"path"`
	SHA256  string `json:"sha256"`
}

type registryIndex struct {
	Version  int             `json:"version"`
	Packages []registryEntry `json:"packages"`
}

const maxRegistryPackages = 1024

// validPackageName: lowercase, starts with a letter,
// then letters/digits/-/_ — the same shape grassc
// accepts for a bare `import "name"`, so a name that
// can be added can always be imported.
func validPackageName(name string) bool {
	if len(name) == 0 || len(name) > 64 {
		return false
	}
	for i := 0; i < len(name); i++ {
		c := name[i]
		switch {
		case c >= 'a' && c <= 'z':
		case i > 0 && ((c >= '0' && c <= '9') || c == '-' || c == '_'):
		default:
			return false
		}
	}
	return true
}

// validPackageVersion: exact x.y.z with an optional
// -prerelease and/or +build suffix of dot-separated
// alphanumerics and hyphens. No ranges, no wildcards.
func validPackageVersion(v string) bool {
	if len(v) == 0 || len(v) > 64 {
		return false
	}
	core := v
	if i := strings.IndexByte(core, '+'); i >= 0 {
		if !validVersionSuffix(core[i+1:]) {
			return false
		}
		core = core[:i]
	}
	if i := strings.IndexByte(core, '-'); i >= 0 {
		if !validVersionSuffix(core[i+1:]) {
			return false
		}
		core = core[:i]
	}
	parts := strings.Split(core, ".")
	if len(parts) != 3 {
		return false
	}
	for _, p := range parts {
		if p == "" || len(p) > 9 {
			return false
		}
		for i := 0; i < len(p); i++ {
			if p[i] < '0' || p[i] > '9' {
				return false
			}
		}
	}
	return true
}

func validVersionSuffix(s string) bool {
	if s == "" {
		return false
	}
	for _, part := range strings.Split(s, ".") {
		if part == "" {
			return false
		}
		for i := 0; i < len(part); i++ {
			c := part[i]
			if !(c >= 'a' && c <= 'z' || c >= 'A' && c <= 'Z' ||
				c >= '0' && c <= '9' || c == '-') {
				return false
			}
		}
	}
	return true
}

func parseNameVersion(s string) (string, string, bool) {
	name, version, found := strings.Cut(s, "@")
	if !found || !validPackageName(name) || !validPackageVersion(version) {
		return "", "", false
	}
	return name, version, true
}

func validSHA256(s string) bool {
	if len(s) != 64 {
		return false
	}
	_, err := hex.DecodeString(s)
	return err == nil && s == strings.ToLower(s)
}

// registryPath resolves --registry / $GRASS_REGISTRY /
// ./registry to the index file. A URL is rejected by
// name: registries are local directories or index
// files, never fetched.
func registryPath(arg string) (string, error) {
	p := arg
	if p == "" {
		p = os.Getenv("GRASS_REGISTRY")
	}
	if p == "" {
		p = "registry"
	}
	if strings.Contains(p, "://") {
		return "", fmt.Errorf("registry %q looks like a URL: registries are local only (no network fetch); point --registry at a local directory or registry.json", p)
	}
	info, err := os.Stat(p)
	if err != nil {
		return "", fmt.Errorf("registry %q: %v (a registry is a local directory holding registry.json; nothing is fetched)", p, err)
	}
	if info.IsDir() {
		return filepath.Join(p, "registry.json"), nil
	}
	if !info.Mode().IsRegular() {
		return "", fmt.Errorf("registry %q is not a directory or a regular index file", p)
	}
	return p, nil
}

// loadRegistry reads and validates the index strictly:
// one JSON value, no unknown fields, bounded size and
// package count, exact name@version pairs, no
// duplicates, and paths that stay inside the registry
// directory and name a .grass file.
func loadRegistry(arg string) (*registryIndex, string, error) {
	indexPath, err := registryPath(arg)
	if err != nil {
		return nil, "", err
	}
	raw, err := readBoundedRegular(indexPath, 1024*1024)
	if err != nil {
		return nil, "", err
	}
	if err := checkDuplicateJSONKeys(raw); err != nil {
		return nil, "", fmt.Errorf("%s is not a valid registry index: %v", indexPath, err)
	}
	var index registryIndex
	dec := json.NewDecoder(strings.NewReader(string(raw)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&index); err != nil {
		return nil, "", fmt.Errorf("%s is not a valid registry index: %v", indexPath, err)
	}
	var extra any
	if err := dec.Decode(&extra); err != io.EOF {
		return nil, "", fmt.Errorf("%s is not a valid registry index: trailing data after the JSON value", indexPath)
	}
	if index.Version != 1 {
		return nil, "", fmt.Errorf("%s has registry version %d, this grass understands version 1", indexPath, index.Version)
	}
	if len(index.Packages) > maxRegistryPackages {
		return nil, "", fmt.Errorf("%s lists %d packages (limit %d)", indexPath, len(index.Packages), maxRegistryPackages)
	}
	seen := map[string]bool{}
	for _, pkg := range index.Packages {
		if !validPackageName(pkg.Name) {
			return nil, "", fmt.Errorf("%s: invalid package name %q (lowercase letter, then letters/digits/-/_)", indexPath, pkg.Name)
		}
		if !validPackageVersion(pkg.Version) {
			return nil, "", fmt.Errorf("%s: invalid version %q for %q (exact x.y.z only; no ranges, no latest)", indexPath, pkg.Version, pkg.Name)
		}
		key := pkg.Name + "@" + pkg.Version
		if seen[key] {
			return nil, "", fmt.Errorf("%s lists %s twice", indexPath, key)
		}
		seen[key] = true
		if !validSHA256(pkg.SHA256) {
			return nil, "", fmt.Errorf("%s has a malformed sha256 for %s", indexPath, key)
		}
		if err := validRegistryRelPath(pkg.Path); err != nil {
			return nil, "", fmt.Errorf("%s: %s: %v", indexPath, key, err)
		}
	}
	sort.Slice(index.Packages, func(i, j int) bool {
		if index.Packages[i].Name != index.Packages[j].Name {
			return index.Packages[i].Name < index.Packages[j].Name
		}
		return index.Packages[i].Version < index.Packages[j].Version
	})
	return &index, indexPath, nil
}

func validRegistryRelPath(p string) error {
	if p == "" || filepath.IsAbs(p) || strings.ContainsRune(p, '\\') ||
		strings.ContainsRune(p, 0) {
		return fmt.Errorf("path %q must be a relative path inside the registry", p)
	}
	if !strings.HasSuffix(p, ".grass") {
		return fmt.Errorf("path %q must name a .grass file", p)
	}
	clean := filepath.Clean(p)
	if clean == ".." || strings.HasPrefix(clean, ".."+string(filepath.Separator)) {
		return fmt.Errorf("path %q escapes the registry directory", p)
	}
	return nil
}

// resolveRegistryEntry maps one index entry to its
// local file and verifies the content against the
// index sha256 before anything is pinned. The
// canonical file must stay inside the canonical
// registry directory, so a symlinked entry cannot
// point the pin outside the registry.
func resolveRegistryEntry(indexPath string, entry registryEntry) (string, []byte, error) {
	dir := filepath.Dir(indexPath)
	// Absolutise first: EvalSymlinks on a relative
	// registry path returns a relative canonical path,
	// and a relative pin path would then be stored
	// verbatim and resolved against the lock directory
	// at compile time — the wrong file.
	absDir, err := filepath.Abs(dir)
	if err != nil {
		return "", nil, err
	}
	dir = absDir
	joined := filepath.Join(dir, filepath.Clean(entry.Path))
	canonDir, err := filepath.EvalSymlinks(dir)
	if err != nil {
		return "", nil, err
	}
	canon, err := filepath.EvalSymlinks(joined)
	if err != nil {
		return "", nil, fmt.Errorf("%s@%s: cannot read %s: %v", entry.Name, entry.Version, joined, err)
	}
	if canon != canonDir && !strings.HasPrefix(canon, canonDir+string(filepath.Separator)) {
		return "", nil, fmt.Errorf("%s@%s: %s resolves outside the registry directory %s; refusing", entry.Name, entry.Version, entry.Path, dir)
	}
	data, err := readBoundedRegular(canon, 32*1024*1024)
	if err != nil {
		return "", nil, err
	}
	sum := sha256.Sum256(data)
	if hex.EncodeToString(sum[:]) != entry.SHA256 {
		return "", nil, fmt.Errorf("%s@%s: %s does not match the registry index sha256 (index %s, file %s); refusing to pin unreviewed content",
			entry.Name, entry.Version, joined, entry.SHA256, hex.EncodeToString(sum[:]))
	}
	return canon, data, nil
}

// parseLockFile reads grass.lock strictly (v1: files
// only; v2: files plus package pins). Exactly one
// JSON value, no unknown fields, every pin validated.
func parseLockFile(lockPath string) (*lockFile, error) {
	raw, err := readBoundedRegular(lockPath, 1024*1024)
	if err != nil {
		return nil, err
	}
	if err := checkDuplicateJSONKeys(raw); err != nil {
		return nil, fmt.Errorf("%s is not a valid lockfile: %v", lockPath, err)
	}
	var lock lockFile
	dec := json.NewDecoder(strings.NewReader(string(raw)))
	dec.DisallowUnknownFields()
	if err := dec.Decode(&lock); err != nil {
		return nil, fmt.Errorf("%s is not a valid lockfile: %v", lockPath, err)
	}
	var extra any
	if err := dec.Decode(&extra); err != io.EOF {
		return nil, fmt.Errorf("%s is not a valid lockfile: trailing data after the JSON value", lockPath)
	}
	if lock.Version != 1 && lock.Version != 2 {
		return nil, fmt.Errorf("%s has lockfile version %d, this grass understands versions 1 and 2", lockPath, lock.Version)
	}
	if lock.Version == 1 && len(lock.Packages) > 0 {
		return nil, fmt.Errorf("%s is not a valid lockfile: version 1 cannot carry package pins (re-run grass add)", lockPath)
	}
	if lock.Entry == "" && len(lock.Packages) == 0 {
		return nil, fmt.Errorf("%s is not a valid lockfile: no entry and no packages", lockPath)
	}
	seenFiles := map[string]bool{}
	for _, f := range lock.Files {
		if f.Path == "" || seenFiles[f.Path] {
			return nil, fmt.Errorf("%s lists file %q twice or empty", lockPath, f.Path)
		}
		seenFiles[f.Path] = true
		if !validSHA256(f.SHA256) || f.Bytes < 0 {
			return nil, fmt.Errorf("%s has a malformed pin for %q", lockPath, f.Path)
		}
	}
	seenPkgs := map[string]bool{}
	for _, p := range lock.Packages {
		if !validPackageName(p.Name) || !validPackageVersion(p.Version) {
			return nil, fmt.Errorf("%s has a malformed package pin %q@%q", lockPath, p.Name, p.Version)
		}
		if seenPkgs[p.Name] {
			return nil, fmt.Errorf("%s pins package %q twice (one version per name)", lockPath, p.Name)
		}
		seenPkgs[p.Name] = true
		if p.Path == "" || !strings.HasSuffix(p.Path, ".grass") ||
			!validSHA256(p.SHA256) || p.Bytes < 0 {
			return nil, fmt.Errorf("%s has a malformed package pin for %q", lockPath, p.Name)
		}
	}
	if lock.Files == nil {
		lock.Files = []lockEntry{}
	}
	return &lock, nil
}

// writeLockFile writes grass.lock atomically, refusing
// a symlinked lock path like cmdLock always has.
func writeLockFile(lockPath string, lock *lockFile) error {
	if isSymlink(lockPath) {
		return fmt.Errorf("%s is a symlink; refusing to rewrite its target (lock the real directory)", lockPath)
	}
	mode := os.FileMode(0o644)
	var before os.FileInfo
	if info, err := os.Stat(lockPath); err == nil {
		if !info.Mode().IsRegular() {
			return fmt.Errorf("%s is not a regular file", lockPath)
		}
		mode = info.Mode()
		before = info
	}
	if lock.Files == nil {
		lock.Files = []lockEntry{}
	}
	sort.Slice(lock.Packages, func(i, j int) bool {
		return lock.Packages[i].Name < lock.Packages[j].Name
	})
	data, err := json.MarshalIndent(lock, "", "  ")
	if err != nil {
		return err
	}
	data = append(data, '\n')
	return writeFileAtomic(lockPath, data, mode, before)
}

// parseRegistryFlags extracts --registry and --fetch.
// --fetch exists only to fail clearly: this grass has
// no network fetch to enable.
func parseRegistryFlags(args []string) (registry string, rest []string, code int) {
	for i := 0; i < len(args); i++ {
		a := args[i]
		switch {
		case a == "--fetch":
			fmt.Fprint(os.Stderr, "grass: --fetch is not supported: registries are local-first and this grass never fetches packages over the network; copy the package into a local registry directory and re-run without --fetch\n")
			return "", nil, 2
		case a == "--registry":
			if i+1 >= len(args) {
				fmt.Fprint(os.Stderr, "grass: --registry needs a local directory or registry.json path\n")
				return "", nil, 2
			}
			registry = args[i+1]
			i++
		case strings.HasPrefix(a, "--registry="):
			registry = strings.TrimPrefix(a, "--registry=")
			if registry == "" {
				fmt.Fprint(os.Stderr, "grass: --registry needs a local directory or registry.json path\n")
				return "", nil, 2
			}
		case strings.HasPrefix(a, "-"):
			fmt.Fprintf(os.Stderr, "grass: unknown argument %q\n", a)
			return "", nil, 2
		default:
			rest = append(rest, a)
		}
	}
	return registry, rest, 0
}

func cmdList(args []string) int {
	args = parseStyleFlags(args)
	registry, rest, code := parseRegistryFlags(args)
	if code != 0 {
		return code
	}
	if len(rest) != 0 {
		fmt.Fprint(os.Stderr, "usage: grass list [--registry <dir>]\n")
		return 2
	}
	index, indexPath, err := loadRegistry(registry)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 1
	}
	if len(index.Packages) == 0 {
		if !style.quiet {
			fmt.Printf("no packages in %s\n", indexPath)
		}
		return 0
	}
	for _, pkg := range index.Packages {
		fmt.Printf("%s@%s  %s\n", pkg.Name, pkg.Version, pkg.Path)
	}
	return 0
}

// cmdAdd pins one exact name@version from the local
// registry into grass.lock: beside the entry file when
// one is named, else in the current directory. An
// existing lock keeps its entry, file pins and other
// packages; adding a name already pinned replaces its
// version (one version per name, because source
// imports by name). File pins are refreshed by
// `grass lock <entry>`, which preserves package pins.
func cmdAdd(args []string) int {
	args = parseStyleFlags(args)
	registry, rest, code := parseRegistryFlags(args)
	if code != 0 {
		return code
	}
	if len(rest) < 1 || len(rest) > 2 {
		fmt.Fprint(os.Stderr, "usage: grass add [--registry <dir>] <name>@<version> [entry.grass]\n")
		return 2
	}
	name, version, ok := parseNameVersion(rest[0])
	if !ok {
		fmt.Fprintf(os.Stderr, "grass: %q is not name@version with an exact version (e.g. grass add math@1.0.0; no ranges, no latest)\n", rest[0])
		return 2
	}
	index, indexPath, err := loadRegistry(registry)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 1
	}
	var entry *registryEntry
	for i := range index.Packages {
		if index.Packages[i].Name == name && index.Packages[i].Version == version {
			entry = &index.Packages[i]
			break
		}
	}
	if entry == nil {
		fmt.Fprintf(os.Stderr, "grass: %s@%s is not in the local registry %s (run: grass list; nothing is fetched over the network)\n", name, version, indexPath)
		return 1
	}
	canon, data, err := resolveRegistryEntry(indexPath, *entry)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 1
	}
	// Lock directory: the entry file's directory, or
	// the current directory for a packages-only lock.
	lockDir, entryName := "", ""
	if len(rest) == 2 {
		if !strings.HasSuffix(rest[1], ".grass") {
			fmt.Fprintf(os.Stderr, "grass: entry %q must name a .grass file\n", rest[1])
			return 2
		}
		abs, err := filepath.Abs(rest[1])
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			return 1
		}
		dir, err := filepath.EvalSymlinks(filepath.Dir(abs))
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			return 1
		}
		lockDir, entryName = dir, filepath.Base(abs)
	} else {
		cwd, err := os.Getwd()
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v\n", err)
			return 1
		}
		if canonCwd, err := filepath.EvalSymlinks(cwd); err == nil {
			cwd = canonCwd
		}
		lockDir = cwd
	}
	lockPath := filepath.Join(lockDir, "grass.lock")
	lock := &lockFile{Version: 2, Entry: entryName, Files: []lockEntry{}}
	if _, err := os.Lstat(lockPath); err == nil {
		existing, err := parseLockFile(lockPath)
		if err != nil {
			fmt.Fprintf(os.Stderr, "grass: %v (fix or remove it; refusing to drop its pins)\n", err)
			return 1
		}
		if entryName != "" && existing.Entry != "" && existing.Entry != entryName {
			fmt.Fprintf(os.Stderr, "grass: %s pins entry %q, not %q; add beside that entry or remove the lock\n", lockPath, existing.Entry, entryName)
			return 1
		}
		lock = existing
		lock.Version = 2
		if lock.Entry == "" {
			lock.Entry = entryName
		}
	}
	relPath, err := filepath.Rel(lockDir, canon)
	if err != nil {
		relPath = canon
	}
	pin := packagePin{
		Name: name, Version: version, Path: relPath,
		SHA256: entry.SHA256, Bytes: int64(len(data)),
	}
	replaced := ""
	for i := range lock.Packages {
		if lock.Packages[i].Name == name {
			if lock.Packages[i].Version != version {
				replaced = lock.Packages[i].Version
			}
			lock.Packages[i] = pin
			goto pinned
		}
	}
	lock.Packages = append(lock.Packages, pin)
pinned:
	if err := writeLockFile(lockPath, lock); err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n", err)
		return 1
	}
	if !style.quiet {
		if replaced != "" {
			fmt.Printf("%s %s@%s (replaced %s@%s; pinned in %s)\n",
				stdoutTheme().pass("Added"), name, version, name, replaced, lockPath)
		} else {
			fmt.Printf("%s %s@%s (pinned in %s)\n",
				stdoutTheme().pass("Added"), name, version, lockPath)
		}
	}
	return 0
}
