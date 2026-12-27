// Watch mode (v3.22): `grass watch <file.grass>`.
//
// Poll-based on purpose: no filesystem-notification dependency, no
// daemon, and the same code path on Linux and Termux. The watched
// set is the entry file plus its transitive imports — the exact
// closure `grassc deps` reports, the same list `grass lock` pins,
// plus deps' unresolved watch spellings (v3.25.1: the symlink
// name an import was reached through, so repointing it is seen)
// — plus grass.policy and grass.lock beside the entry (both can
// change what a compile does; either may be absent, and creating
// one is then a change like any other). The loader caps a program
// at 64 files, so the set is bounded by construction.
//
// Change detection is by resolved identity plus content hash
// (sha256), never mtime alone: touching a file does not rerun, a
// same-size, same-mtime edit does, and a symlink repoint does
// even to identical bytes. Every poll hashes the whole set;
// source files are small,
// and --interval bounds how often that happens. A detected change
// must stay stable for the debounce window before it reruns, so an
// editor writing a file in several steps (or several files in a
// row) produces one rerun, not one per write. A change that is
// reverted inside the window cancels the rerun.
//
// Each attempt recompiles through the same grassc pipeline as
// `grass run`, into a temp dir removed on exit. Compile errors are
// reported and watch keeps polling; fixing the file reruns. A
// deleted entry or import is a compile error like any other, and
// restoring it reruns — the set retains the last known closure
// while deps cannot be listed, so the restored path is watched.
// When deps itself fails (missing or unparseable import), watch
// also retries deps at most once a second: creating the missing
// import, or fixing a newly added one that was never in the
// closure, is then noticed without touching the entry. That retry
// is the only grassc spawn between attempts, and only while the
// program is broken.
//
// The program's stdin is /dev/null: the terminal belongs to watch
// (Ctrl-C), and read_stdin sees EOF, exactly as in the REPL.
// Stdout/stderr pass through undecorated; watch's own status lines
// go to stderr, so stdout is the program's alone. There are no
// program arguments (args() is empty), matching `grass run`.
//
// A still-running program is killed on the next change, before
// recompiling: SIGTERM to its process group, a bounded grace,
// then SIGKILL to the group — escalated until the group is
// empty, never merely until the leader exits (v3.25.2: a
// depth-2 grandchild trapping SIGTERM outlived both and was
// orphaned). A program that exits leaving a grandchild in the
// group has that remainder reaped the same way. What is
// running therefore always matches the last successful
// compile of the current source; a broken edit leaves nothing
// running, with the error shown, rather than a stale program
// silently serving old code. Ctrl-C stops the program the same
// way and exits 0; SIGTERM cleans up the same way and exits
// 143. A program that ignores SIGTERM and cannot be SIGKILLed
// (uninterruptible sleep) is abandoned after the bounded wait
// rather than hanging watch forever; it is reaped whenever it
// does die, or by init after watch exits. A child that
// setsid/setpgid itself out of the group escapes this, as
// stated in the README.
package main

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"os/exec"
	"os/signal"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"syscall"
	"time"
)

// Watch bounds. The poll interval is the user's knob; debounce and
// kill grace are fixed so behaviour does not depend on flag
// combinations nobody tested.
const (
	watchDefaultInterval = 500 * time.Millisecond
	watchMinInterval     = 50 * time.Millisecond
	watchMaxInterval     = 60 * time.Second
	watchDebounce        = 300 * time.Millisecond
	watchKillGrace       = 2 * time.Second
	watchKillWait        = 5 * time.Second
	// watchDepsRetry bounds grassc deps retries while the
	// program is broken (see the package comment).
	watchDepsRetry = time.Second
	// watchMaxSet caps the retained watch set while deps is
	// broken; a real closure is at most 64 files (loader cap).
	watchMaxSet = 256
	// watchHashCap bounds one file's hash read; the loader
	// refuses sources over 32 MiB anyway.
	watchHashCap = 32 * 1024 * 1024
)

const watchUsage = "usage: grass watch [--interval <ms>] <file.grass> [--interactive|--strict]\n" +
	"       --interval is the poll interval in milliseconds (50..60000, default 500)\n"

type watchConfig struct {
	entry    string
	interval time.Duration
	mode     string
}

// parseWatchArgs is pure so the bounds are unit-testable.
func parseWatchArgs(args []string) (watchConfig, error) {
	cfg := watchConfig{interval: watchDefaultInterval, mode: "auto"}
	intervalSet := false
	for i := 0; i < len(args); i++ {
		arg := args[i]
		switch {
		case arg == "--interval" || strings.HasPrefix(arg, "--interval="):
			if intervalSet {
				return cfg, fmt.Errorf("--interval given twice (keep one)")
			}
			intervalSet = true
			value := strings.TrimPrefix(arg, "--interval=")
			if arg == "--interval" {
				if i+1 >= len(args) {
					return cfg, fmt.Errorf("--interval needs a value in milliseconds")
				}
				i++
				value = args[i]
			}
			ms, err := strconv.Atoi(value)
			if err != nil {
				return cfg, fmt.Errorf("--interval must be an integer number of milliseconds (got %q)", value)
			}
			cfg.interval = time.Duration(ms) * time.Millisecond
			if cfg.interval < watchMinInterval || cfg.interval > watchMaxInterval {
				return cfg, fmt.Errorf("--interval must be %d..%d ms (got %d)", watchMinInterval/time.Millisecond, watchMaxInterval/time.Millisecond, ms)
			}
		case arg == "--interactive" || arg == "--strict":
			cfg.mode = strings.TrimPrefix(arg, "--")
		case strings.HasPrefix(arg, "-"):
			return cfg, fmt.Errorf("unknown argument %q", arg)
		case cfg.entry == "":
			cfg.entry = arg
		default:
			return cfg, fmt.Errorf("unknown argument %q", arg)
		}
	}
	if cfg.entry == "" {
		return cfg, fmt.Errorf("watch needs a file")
	}
	return cfg, nil
}

// watchSnapshot is the content state of the watched set at one
// poll: path -> "missing", "error:...", or the sha256 of the
// contents. Equality is the whole change test.
type watchSnapshot map[string]string

func (s watchSnapshot) equal(other watchSnapshot) bool {
	return maps.Equal(s, other)
}

// watchExit is how a watched program ended.
type watchExit struct {
	code   int    // exit code, or 128+signal when signaled
	signal string // signal name when signaled, else ""
}

// watchProc is one running program. Done delivers exactly one
// exit. Stop terminates it (group SIGTERM, grace, group SIGKILL)
// and returns within grace+watchKillWait even if it cannot die.
type watchProc interface {
	Done() <-chan watchExit
	Stop(grace time.Duration)
}

// watchSource is the loop's view of the world: snapshot the
// watched set, and attempt one compile+run. attempt returns the
// snapshot the attempt compiled from (the new baseline: edits
// during the compile differ from it at the next poll) and reports
// its own diagnostics; a non-nil error means no program is
// running and watch should keep polling, except
// errWatchInterrupted, which ends watch cleanly.
type watchSource interface {
	snapshot(now time.Time) watchSnapshot
	attempt() (watchProc, watchSnapshot, error)
}

var (
	errWatchAttempt     = errors.New("watch attempt failed")
	errWatchInterrupted = errors.New("watch interrupted")
)

// runWatchLoop is the watch state machine. Ticks carry their own
// time, so tests drive it with a fake clock and no sleeping: the
// debounce deadline is computed from tick times, never the wall
// clock. Signals end the loop after stopping the program: Ctrl-C
// exits 0, SIGTERM exits 143.
func runWatchLoop(src watchSource, debounce, grace time.Duration,
	ticks <-chan time.Time, sigs <-chan os.Signal,
	logf func(format string, args ...any)) int {

	proc, baseline, err := src.attempt()
	if errors.Is(err, errWatchInterrupted) {
		return watchInterruptedCode(sigs)
	}
	if err != nil {
		logf("grass watch: compile failed; watching for changes\n")
	} else {
		logf("grass watch: running\n")
	}

	var pending watchSnapshot
	var deadline time.Time
	pendingSet := false

	for {
		var done <-chan watchExit
		if proc != nil {
			done = proc.Done()
		}
		select {
		case sig := <-sigs:
			logf("grass watch: stopping\n")
			if proc != nil {
				proc.Stop(grace)
			}
			if sig == syscall.SIGTERM {
				return 143
			}
			return 0
		case exit := <-done:
			// The leader exiting is not the tree being
			// gone (v3.25.2): a grandchild left in the
			// group is reaped with the same escalation,
			// not orphaned to init. No remainder, no wait.
			proc.Stop(grace)
			proc = nil
			switch {
			case exit.signal != "":
				logf("grass watch: program killed by %s; watching for changes\n", exit.signal)
			case exit.code != 0:
				logf("grass watch: program exited with code %d; watching for changes\n", exit.code)
			default:
				logf("grass watch: program exited; watching for changes\n")
			}
		case now := <-ticks:
			snap := src.snapshot(now)
			if snap.equal(baseline) {
				// No change, or a change reverted inside
				// the debounce window: nothing to do.
				pendingSet = false
				continue
			}
			if !pendingSet || !snap.equal(pending) {
				// First sighting, or still changing:
				// (re)start the debounce window.
				pending, deadline, pendingSet = snap, now.Add(debounce), true
				continue
			}
			if now.Before(deadline) {
				continue
			}
			logf("grass watch: change detected; rerunning\n")
			if proc != nil {
				proc.Stop(grace)
				proc = nil
			}
			pendingSet = false
			proc, baseline, err = src.attempt()
			if errors.Is(err, errWatchInterrupted) {
				return watchInterruptedCode(sigs)
			}
			if err != nil {
				logf("grass watch: compile failed; watching for changes\n")
			} else {
				logf("grass watch: running\n")
			}
		}
	}
}

// watchInterruptedCode picks the exit code when a signal
// cancelled an in-flight attempt: the signal is already queued
// on sigs, and SIGTERM still exits 143, not 0.
func watchInterruptedCode(sigs <-chan os.Signal) int {
	select {
	case sig := <-sigs:
		if sig == syscall.SIGTERM {
			return 143
		}
	default:
	}
	return 0
}

// fileWatchSource is the real watchSource: deps closure + hashes
// for snapshots, grassc compile + child process for attempts.
type fileWatchSource struct {
	ctx        context.Context
	entry      string // as given, for grassc and diagnostics
	entryAbs   string
	policyPath string // as compile() forms it, for grassc
	policyAbs  string
	lockAbs    string
	binPath    string
	mode       string
	interval   time.Duration

	set           []string // watched paths, sorted, deduped
	depsBroken    bool
	lastDepsRetry time.Time
}

func (s *fileWatchSource) baseSet() []string {
	return []string{s.entryAbs, s.policyAbs, s.lockAbs}
}

// unionWatchSet merges additions into set, sorted and deduped.
func unionWatchSet(set []string, additions ...string) []string {
	seen := map[string]bool{}
	var out []string
	for _, p := range append(append([]string(nil), set...), additions...) {
		if p == "" || seen[p] {
			continue
		}
		seen[p] = true
		out = append(out, p)
	}
	sort.Strings(out)
	return out
}

// watchFileState is one watched path's state: its resolved
// identity plus the content hash. The identity (v3.25.1
// MEDIUM) is what makes a symlink repoint a change even to
// identical bytes — the canonical target, or the link target
// of a dangling symlink — because nested imports and package
// pins resolve through where the link points, not only what
// it currently reads. Missing and unreadable are states, not
// errors: deleting a file is a change, restoring it is
// another, and a FIFO or device is a stable error state
// rather than a hang (non-blocking open, regular-file check —
// the readBoundedRegular shape).
func watchFileState(path string) string {
	identity := ""
	if resolved, err := filepath.EvalSymlinks(path); err == nil {
		identity = resolved
	} else if target, err := os.Readlink(path); err == nil {
		identity = "link->" + target
	}
	f, err := openNonblock(path)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			if identity != "" {
				return "missing:" + identity
			}
			return "missing"
		}
		return identity + "\x00error:" + err.Error()
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil {
		return identity + "\x00error:" + err.Error()
	}
	if !info.Mode().IsRegular() {
		return identity + "\x00error:not a regular file"
	}
	h := sha256.New()
	n, err := io.Copy(h, io.LimitReader(f, watchHashCap+1))
	if err != nil {
		return identity + "\x00error:" + err.Error()
	}
	if n > watchHashCap {
		return identity + "\x00error:too large"
	}
	return identity + "\x00" + hex.EncodeToString(h.Sum(nil))
}

func (s *fileWatchSource) snapshotAt(now time.Time, allowDepsRetry bool) watchSnapshot {
	if allowDepsRetry && s.depsBroken {
		retry := s.interval
		if retry < watchDepsRetry {
			retry = watchDepsRetry
		}
		if !now.Before(s.lastDepsRetry.Add(retry)) {
			s.lastDepsRetry = now
			if files, watch, _, ok := depsFilesDiag(s.ctx, s.entry); ok {
				// The closure is listable again (missing
				// import created, broken import fixed):
				// adopting it makes this snapshot differ
				// from the baseline, which is the rerun
				// trigger. A still-broken deps adopts
				// nothing, so no spurious rerun.
				s.set = unionWatchSet(append(files, watch...), s.baseSet()...)
				s.depsBroken = false
			}
		}
	}
	snap := make(watchSnapshot, len(s.set))
	for _, path := range s.set {
		snap[path] = watchFileState(path)
	}
	return snap
}

func (s *fileWatchSource) snapshot(now time.Time) watchSnapshot {
	return s.snapshotAt(now, true)
}

func (s *fileWatchSource) attempt() (watchProc, watchSnapshot, error) {
	now := time.Now()
	files, watch, diags, ok := depsFilesDiag(s.ctx, s.entry)
	if s.ctx.Err() != nil {
		return nil, s.snapshotAt(now, false), errWatchInterrupted
	}
	if !ok {
		// Retain the last known closure (restoring a deleted
		// import must trigger) and add any file the
		// diagnostics name. Bounded: past the cap the set
		// resets to the base files plus the named ones.
		if len(s.set) > watchMaxSet {
			s.set = s.baseSet()
		}
		s.set = unionWatchSet(s.set, s.baseSet()...)
		for _, d := range diags {
			if d.File == "" || !strings.HasSuffix(d.File, ".grass") {
				continue
			}
			abs := d.File
			if !filepath.IsAbs(abs) {
				if joined, err := filepath.Abs(abs); err == nil {
					abs = joined
				}
			}
			s.set = unionWatchSet(s.set, abs)
		}
		s.depsBroken = true
		s.lastDepsRetry = now
		printDiagnostics(diags)
		return nil, s.snapshotAt(now, false), errWatchAttempt
	}
	// Canonical files plus the unresolved watch
	// spellings (v3.25.1): a symlink import is watched
	// under its own name, so repointing it changes the
	// snapshot instead of leaving the stale program up.
	s.set = unionWatchSet(append(files, watch...), s.baseSet()...)
	s.depsBroken = false
	// Baseline before compiling: an edit during the compile
	// differs from it at the next poll and reruns.
	baseline := s.snapshotAt(now, false)

	diags, _ = runGrasscContext(s.ctx, s.entry, s.binPath, s.mode, s.policyPath, "native")
	if s.ctx.Err() != nil {
		return nil, baseline, errWatchInterrupted
	}
	if diags != nil {
		printDiagnostics(diags)
		return nil, baseline, errWatchAttempt
	}

	cmd := exec.Command(s.binPath)
	// Stdin nil is /dev/null (os/exec connects the null device):
	// the terminal belongs to watch; read_stdin sees EOF.
	cmd.Stdout = os.Stdout
	cmd.Stderr = os.Stderr
	setProcessGroup(cmd)
	if err := cmd.Start(); err != nil {
		fmt.Fprintf(os.Stderr, "grass watch: could not run the built program: %v\n", err)
		return nil, baseline, errWatchAttempt
	}
	proc := &execWatchProc{cmd: cmd, done: make(chan watchExit, 1)}
	go func() {
		err := cmd.Wait()
		exit := watchExit{}
		if err != nil {
			if exitErr, isExit := err.(*exec.ExitError); isExit {
				if code := exitErr.ExitCode(); code >= 0 {
					exit.code = code
				} else if status, isStatus := exitErr.ProcessState.Sys().(syscall.WaitStatus); isStatus && status.Signaled() {
					exit.code = 128 + int(status.Signal())
					exit.signal = status.Signal().String()
				} else {
					exit.code = 1
				}
			} else {
				exit.code = 1
			}
		}
		proc.done <- exit
	}()
	return proc, baseline, nil
}

// setProcessGroupKill puts a context-bound command in its
// own process group and makes cancellation kill the whole
// group, not just the direct child (v3.25.1 MEDIUM): a
// Grass program blocked in exec(), or grassc's cc link step,
// must not outlive the timeout/interrupt that killed its
// parent. Every CommandContext spawn in the CLI goes through
// here; the exec runtime keeps its child in the program's
// group so the group is the whole tree (barring a child that
// setsid/setpgid itself away, stated in the README).
func setProcessGroupKill(cmd *exec.Cmd) {
	setProcessGroup(cmd)
	cmd.Cancel = func() error {
		if cmd.Process == nil {
			return os.ErrProcessDone
		}
		return killProcessGroup(cmd.Process.Pid, syscall.SIGKILL)
	}
	cmd.WaitDelay = 5 * time.Second
}

// terminateProcessGroup ends a whole process group, not
// just its leader (v3.25.2 MEDIUM): SIGTERM to the group,
// the grace, then SIGKILL to the group, waiting bounded
// for the group to be empty at each stage. The old shape
// waited on the leader's exit, so a depth-2 grandchild
// trapping SIGTERM survived: leader and exec child died
// on the TERM, the wait returned, and the SIGKILL was
// never sent. An already-empty group is a no-op (and is
// never signalled, so a reused pgid is not hit in the
// common path; the probe-to-signal race that remains is
// the usual one, stated). A member that cannot die
// (uninterruptible sleep) is abandoned after the bounded
// final wait rather than hanging the caller.
func terminateProcessGroup(pid int, grace time.Duration) {
	if !processGroupAlive(pid) {
		return
	}
	_ = killProcessGroup(pid, syscall.SIGTERM)
	if waitProcessGroupGone(pid, grace) {
		return
	}
	_ = killProcessGroup(pid, syscall.SIGKILL)
	waitProcessGroupGone(pid, watchKillWait)
}

// waitProcessGroupGone polls the group probe until the
// group is empty or the bound passes.
func waitProcessGroupGone(pid int, bound time.Duration) bool {
	deadline := time.Now().Add(bound)
	for {
		if !processGroupAlive(pid) {
			return true
		}
		if !time.Now().Before(deadline) {
			return false
		}
		time.Sleep(10 * time.Millisecond)
	}
}

// runGroupCommand runs a setProcessGroupKill command and
// then reaps any group remainder (v3.25.2, same class):
// cancellation already SIGKILLs the group, but a leader
// that exits on its own can leave a TERM-trapping
// grandchild behind in it — test, REPL and LSP diagnose
// must not orphan it either. No remainder, no wait.
func runGroupCommand(cmd *exec.Cmd) error {
	err := cmd.Run()
	if cmd.Process != nil {
		terminateProcessGroup(cmd.Process.Pid, watchKillGrace)
	}
	return err
}

// runMaybeGroupCommand is runGroupCommand for the spawns
// that only take a process group in their cancellable
// form: without a group of its own the child's pid is in
// our group, and terminating "its" group would kill us.
func runMaybeGroupCommand(cmd *exec.Cmd, grouped bool) error {
	if !grouped {
		return cmd.Run()
	}
	return runGroupCommand(cmd)
}

// execWatchProc is a running program in its own process group
// (Linux/Android; see watch_proc_*.go for the fallback).
type execWatchProc struct {
	cmd  *exec.Cmd
	done chan watchExit
}

func (p *execWatchProc) Done() <-chan watchExit { return p.done }

// Stop terminates the whole process group (see
// terminateProcessGroup): SIGTERM, grace, SIGKILL, each
// bounded by the group being empty — never by the
// leader's exit alone (v3.25.2 MEDIUM). A program that
// already exited with an empty group is a no-op; one
// that left a grandchild behind has it reaped here.
func (p *execWatchProc) Stop(grace time.Duration) {
	terminateProcessGroup(p.cmd.Process.Pid, grace)
}

// cmdWatch returns the process exit code; deferred temp-dir
// cleanup runs because main is the only os.Exit caller.
func cmdWatch(args []string) int {
	args = parseStyleFlags(args)
	cfg, err := parseWatchArgs(args)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass: %v\n%s", err, watchUsage)
		return 2
	}
	if _, err := findGrassc(); err != nil {
		fmt.Fprintf(os.Stderr, "grass watch: %v\n", err)
		return 1
	}
	entryAbs, err := filepath.Abs(cfg.entry)
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass watch: %v\n", err)
		return 1
	}
	dir, err := os.MkdirTemp("", "grass-watch-*")
	if err != nil {
		fmt.Fprintf(os.Stderr, "grass watch: could not create temp dir: %v\n", err)
		return 1
	}
	defer os.RemoveAll(dir)

	// One signal context cancels an in-flight deps/compile; the
	// loop's own channel handles the running-program phase and
	// picks the exit code. Both receive the same signal.
	ctx, stopCtx := signal.NotifyContext(context.Background(), os.Interrupt, syscall.SIGTERM)
	defer stopCtx()
	sigs := make(chan os.Signal, 1)
	signal.Notify(sigs, os.Interrupt, syscall.SIGTERM)
	defer signal.Stop(sigs)

	entryDir := filepath.Dir(entryAbs)
	src := &fileWatchSource{
		ctx:        ctx,
		entry:      cfg.entry,
		entryAbs:   entryAbs,
		policyPath: filepath.Join(filepath.Dir(cfg.entry), "grass.policy"),
		policyAbs:  filepath.Join(entryDir, "grass.policy"),
		lockAbs:    filepath.Join(entryDir, "grass.lock"),
		binPath:    filepath.Join(dir, "program"),
		mode:       cfg.mode,
		interval:   cfg.interval,
	}
	src.set = src.baseSet()

	logf := func(format string, args ...any) {
		if !style.quiet {
			fmt.Fprintf(os.Stderr, format, args...)
		}
	}
	if cfg.mode != "auto" {
		logf("grass: --%s is inert since v2.0.0 (reference counting; no ownership trade-off to decide)\n", cfg.mode)
	}
	logf("grass watch: %s — poll %dms, debounce %dms, program stdin /dev/null; Ctrl-C stops\n",
		cfg.entry, cfg.interval/time.Millisecond, watchDebounce/time.Millisecond)

	ticker := time.NewTicker(cfg.interval)
	defer ticker.Stop()
	return runWatchLoop(src, watchDebounce, watchKillGrace, ticker.C, sigs, logf)
}
