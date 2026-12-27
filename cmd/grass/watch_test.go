// Tests for watch mode (v3.22). The loop tests drive the state
// machine with a fake source, fake processes, and tick-carried
// fake time — no sleeping, no wall clock. The end-to-end tests
// run the real binary against the real grassc: edit an import,
// break the entry, delete and restore it, kill a running program,
// Ctrl-C out.

package main

import (
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"
	"testing"
	"time"
)

// TestWatchParseArgs: interval forms and bounds, mode flags,
// usage errors, and the help surface naming the command.
func TestWatchParseArgs(t *testing.T) {
	cfg, err := parseWatchArgs([]string{"main.grass"})
	if err != nil || cfg.entry != "main.grass" || cfg.interval != watchDefaultInterval || cfg.mode != "auto" {
		t.Fatalf("default: cfg=%+v err=%v", cfg, err)
	}
	cfg, err = parseWatchArgs([]string{"--interval", "50", "main.grass", "--strict"})
	if err != nil || cfg.interval != 50*time.Millisecond || cfg.mode != "strict" {
		t.Fatalf("interval+mode: cfg=%+v err=%v", cfg, err)
	}
	cfg, err = parseWatchArgs([]string{"main.grass", "--interval=60000"})
	if err != nil || cfg.interval != 60*time.Second {
		t.Fatalf("interval=: cfg=%+v err=%v", cfg, err)
	}
	for _, args := range [][]string{
		{},
		{"a.grass", "b.grass"},
		{"--interval"},
		{"--interval", "49", "a.grass"},
		{"--interval", "60001", "a.grass"},
		{"--interval", "0", "a.grass"},
		{"--interval", "-5", "a.grass"},
		{"--interval", "fast", "a.grass"},
		{"--interval", "100", "--interval=200", "a.grass"},
		{"--target", "wasm32", "a.grass"},
		{"--bogus", "a.grass"},
	} {
		if _, err := parseWatchArgs(args); err == nil {
			t.Errorf("parseWatchArgs(%v): want error", args)
		}
	}
	if !strings.Contains(usage(), "grass watch [--interval ms] <file.grass>") {
		t.Fatalf("usage does not name watch:\n%s", usage())
	}
	// Usage errors exit 2 through the real dispatch shape.
	work := t.TempDir()
	grass := buildGrass(t, work)
	code, _, stderr := runGrass(t, grass, nil, "watch", "--interval", "1", "a.grass")
	if code != 2 || !strings.Contains(stderr, "usage: grass watch") {
		t.Fatalf("watch bad interval: code=%d stderr=%q", code, stderr)
	}
}

// TestWatchSnapshotHashAndMissing: content hash decides, not
// mtime or size; delete/restore and creating grass.lock are
// state changes; restoring identical bytes restores the snapshot.
func TestWatchSnapshotHashAndMissing(t *testing.T) {
	work := t.TempDir()
	entry := writeFile(t, work, "main.grass", "fn main() { print(1) }\n")
	lib := writeFile(t, work, "lib.grass", "fn value() => 1\n")
	src := &fileWatchSource{
		entryAbs:  entry,
		policyAbs: filepath.Join(work, "grass.policy"),
		lockAbs:   filepath.Join(work, "grass.lock"),
	}
	src.set = unionWatchSet([]string{entry, lib}, src.baseSet()...)
	now := time.Now()
	base := src.snapshotAt(now, false)
	if base[src.lockAbs] != "missing" || base[entry] == "missing" {
		t.Fatalf("base snapshot: %v", base)
	}
	// Touching (mtime only) is not a change.
	later := now.Add(time.Hour)
	if err := os.Chtimes(lib, later, later); err != nil {
		t.Fatal(err)
	}
	if got := src.snapshotAt(now, false); !got.equal(base) {
		t.Fatalf("touch changed snapshot: %v vs %v", got, base)
	}
	// Same-size content edit is a change.
	writeFile(t, work, "lib.grass", "fn value() => 2\n")
	changed := src.snapshotAt(now, false)
	if changed.equal(base) || changed[lib] == base[lib] {
		t.Fatalf("same-size edit not detected: %v", changed)
	}
	// Delete is a change; restore of identical bytes is the
	// original snapshot again.
	if err := os.Remove(lib); err != nil {
		t.Fatal(err)
	}
	if got := src.snapshotAt(now, false); got[lib] != "missing" || got.equal(changed) {
		t.Fatalf("delete not detected: %v", got)
	}
	writeFile(t, work, "lib.grass", "fn value() => 2\n")
	if got := src.snapshotAt(now, false); !got.equal(changed) {
		t.Fatalf("identical restore differs: %v vs %v", got, changed)
	}
	// Creating grass.lock beside the entry is a change.
	writeFile(t, work, "grass.lock", "{}\n")
	if got := src.snapshotAt(now, false); got.equal(changed) || got[src.lockAbs] == "missing" {
		t.Fatalf("lock creation not detected: %v", got)
	}
}

// fakeWatchProc records Stop calls; exit delivers the exit.
type fakeWatchProc struct {
	done    chan watchExit
	stopped int
}

func (p *fakeWatchProc) Done() <-chan watchExit { return p.done }
func (p *fakeWatchProc) Stop(grace time.Duration) {
	p.stopped++
}
func (p *fakeWatchProc) exit(code int) { p.done <- watchExit{code: code} }

// fakeWatchSource scripts snapshots and attempt outcomes. The
// test mutates snap, then sends a tick: the channel hand-off
// orders the write before the loop's snapshot read. snapshot
// reports each call on snapSeen so the test can assert "no rerun
// yet" only after the loop really processed the tick.
type fakeWatchSource struct {
	snap        watchSnapshot
	attemptErrs []error
	attempts    int
	procs       []*fakeWatchProc
	snapSeen    chan struct{}
}

func (s *fakeWatchSource) snapshot(now time.Time) watchSnapshot {
	s.snapSeen <- struct{}{}
	out := make(watchSnapshot, len(s.snap))
	for k, v := range s.snap {
		out[k] = v
	}
	return out
}

func (s *fakeWatchSource) attempt() (watchProc, watchSnapshot, error) {
	s.attempts++
	baseline := make(watchSnapshot, len(s.snap))
	for k, v := range s.snap {
		baseline[k] = v
	}
	if s.attempts-1 < len(s.attemptErrs) && s.attemptErrs[s.attempts-1] != nil {
		return nil, baseline, s.attemptErrs[s.attempts-1]
	}
	proc := &fakeWatchProc{done: make(chan watchExit, 1)}
	s.procs = append(s.procs, proc)
	return proc, baseline, nil
}

type watchLoopHarness struct {
	src   *fakeWatchSource
	ticks chan time.Time
	sigs  chan os.Signal
	logs  chan string
	code  chan int
	seen  []string
	t0    time.Time
}

func startWatchLoop(t *testing.T, src *fakeWatchSource) *watchLoopHarness {
	t.Helper()
	h := &watchLoopHarness{
		src:   src,
		ticks: make(chan time.Time),
		sigs:  make(chan os.Signal, 1),
		logs:  make(chan string, 64),
		code:  make(chan int, 1),
		t0:    time.Unix(1700000000, 0),
	}
	src.snapSeen = make(chan struct{}, 64)
	go func() {
		h.code <- runWatchLoop(src, watchDebounce, watchKillGrace, h.ticks, h.sigs,
			func(format string, args ...any) {
				h.logs <- strings.TrimSpace(fmt.Sprintf(format, args...))
			})
	}()
	return h
}

// waitLog consumes log lines until one contains substr.
func (h *watchLoopHarness) waitLog(t *testing.T, substr string) {
	t.Helper()
	deadline := time.After(10 * time.Second)
	for {
		select {
		case line := <-h.logs:
			h.seen = append(h.seen, line)
			if strings.Contains(line, substr) {
				return
			}
		case <-deadline:
			t.Fatalf("waiting for log %q; seen %v", substr, h.seen)
		}
	}
}

// tick sends one poll at t0+offset and waits until the loop has
// taken that snapshot. A trigger, if any, happens after the
// snapshot inside the same tick handling; waitLog then orders
// any attempt assertions.
func (h *watchLoopHarness) tick(t *testing.T, offset time.Duration) {
	t.Helper()
	h.ticks <- h.t0.Add(offset)
	select {
	case <-h.src.snapSeen:
	case <-time.After(10 * time.Second):
		t.Fatal("loop did not take snapshot")
	}
}

func (h *watchLoopHarness) finish(t *testing.T, sig os.Signal, wantCode int) {
	t.Helper()
	h.sigs <- sig
	select {
	case code := <-h.code:
		if code != wantCode {
			t.Fatalf("loop exit code=%d, want %d; logs %v", code, wantCode, h.seen)
		}
	case <-time.After(10 * time.Second):
		t.Fatalf("loop did not exit on %v; logs %v", sig, h.seen)
	}
}

// TestWatchLoopDebounceAndErrors: initial run, debounce window
// (continued edits extend it, revert cancels), old program
// stopped before rerun, compile error keeps watching, child exit
// does not rerun, Ctrl-C stops the program and exits 0.
func TestWatchLoopDebounceAndErrors(t *testing.T) {
	src := &fakeWatchSource{
		snap:        watchSnapshot{"a.grass": "1"},
		attemptErrs: []error{nil, nil, errWatchAttempt, nil, nil},
	}
	h := startWatchLoop(t, src)
	h.waitLog(t, "running")
	if src.attempts != 1 {
		t.Fatalf("attempts=%d, want initial 1", src.attempts)
	}
	// No change: no rerun.
	h.tick(t, 0)
	// Change at +100ms, still inside debounce at +200ms.
	src.snap["a.grass"] = "2"
	h.tick(t, 100*time.Millisecond)
	h.tick(t, 200*time.Millisecond)
	if src.attempts != 1 {
		t.Fatalf("reran inside debounce: attempts=%d", src.attempts)
	}
	// Still editing at +350ms extends the window to +650ms.
	src.snap["a.grass"] = "3"
	h.tick(t, 350*time.Millisecond)
	h.tick(t, 600*time.Millisecond)
	if src.attempts != 1 {
		t.Fatalf("reran before extended deadline: attempts=%d", src.attempts)
	}
	h.tick(t, 650*time.Millisecond)
	h.waitLog(t, "change detected")
	h.waitLog(t, "running")
	if src.attempts != 2 || src.procs[0].stopped != 1 {
		t.Fatalf("attempts=%d old stopped=%d, want 2/1", src.attempts, src.procs[0].stopped)
	}
	// Edit reverted inside the window cancels the rerun.
	src.snap["a.grass"] = "4"
	h.tick(t, 700*time.Millisecond)
	src.snap["a.grass"] = "3"
	h.tick(t, 800*time.Millisecond)
	h.tick(t, 2000*time.Millisecond)
	if src.attempts != 2 {
		t.Fatalf("reverted edit reran: attempts=%d", src.attempts)
	}
	// Compile error: old program stopped, nothing running,
	// watch continues.
	src.snap["a.grass"] = "5"
	h.tick(t, 2100*time.Millisecond)
	h.tick(t, 2400*time.Millisecond)
	h.waitLog(t, "compile failed")
	if src.attempts != 3 || src.procs[1].stopped != 1 {
		t.Fatalf("attempts=%d stopped=%d, want 3/1", src.attempts, src.procs[1].stopped)
	}
	// Fix reruns.
	src.snap["a.grass"] = "6"
	h.tick(t, 2500*time.Millisecond)
	h.tick(t, 2800*time.Millisecond)
	h.waitLog(t, "running")
	if src.attempts != 4 {
		t.Fatalf("attempts=%d, want 4", src.attempts)
	}
	// Child exit is reported and does not rerun by itself.
	src.procs[2].exit(3)
	h.waitLog(t, "exited with code")
	h.tick(t, 3000*time.Millisecond)
	if src.attempts != 4 {
		t.Fatalf("child exit reran: attempts=%d", src.attempts)
	}
	// Next change runs again; Ctrl-C stops it and exits 0.
	src.snap["a.grass"] = "7"
	h.tick(t, 3100*time.Millisecond)
	h.tick(t, 3400*time.Millisecond)
	h.waitLog(t, "running")
	h.finish(t, os.Interrupt, 0)
	if src.attempts != 5 || src.procs[3].stopped != 1 {
		t.Fatalf("attempts=%d stopped=%d, want 5/1", src.attempts, src.procs[3].stopped)
	}
}

// TestWatchLoopDeleteRestoreAndTerm: starting on a missing file
// reports and keeps watching; creating it runs; deleting it
// stops the program and reports; restoring reruns; SIGTERM
// cleans up and exits 143.
func TestWatchLoopDeleteRestoreAndTerm(t *testing.T) {
	src := &fakeWatchSource{
		snap:        watchSnapshot{"a.grass": "missing"},
		attemptErrs: []error{errWatchAttempt, nil, errWatchAttempt, nil},
	}
	h := startWatchLoop(t, src)
	h.waitLog(t, "compile failed")
	src.snap["a.grass"] = "hash1"
	h.tick(t, 0)
	h.tick(t, 300*time.Millisecond)
	h.waitLog(t, "running")
	src.snap["a.grass"] = "missing"
	h.tick(t, 400*time.Millisecond)
	h.tick(t, 700*time.Millisecond)
	h.waitLog(t, "compile failed")
	if src.procs[0].stopped != 1 {
		t.Fatalf("deleted entry left program running: stopped=%d", src.procs[0].stopped)
	}
	src.snap["a.grass"] = "hash2"
	h.tick(t, 800*time.Millisecond)
	h.tick(t, 1100*time.Millisecond)
	h.waitLog(t, "running")
	h.finish(t, syscall.SIGTERM, 143)
	if src.attempts != 4 || src.procs[1].stopped != 1 {
		t.Fatalf("attempts=%d stopped=%d, want 4/1", src.attempts, src.procs[1].stopped)
	}
}

// startWatchBinary runs the real `grass watch` with stdout and
// stderr in files the test can poll without racing a builder.
func startWatchBinary(t *testing.T, grass, grassc, work, entry string) (*exec.Cmd, string, string, chan error, chan struct{}) {
	t.Helper()
	outPath := filepath.Join(work, "watch-stdout.txt")
	errPath := filepath.Join(work, "watch-stderr.txt")
	outFile, err := os.Create(outPath)
	if err != nil {
		t.Fatal(err)
	}
	errFile, err := os.Create(errPath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { outFile.Close(); errFile.Close() })
	cmd := exec.Command(grass, "watch", "--interval", "50", entry)
	cmd.Dir = work
	cmd.Env = append(os.Environ(), "GRASS_GRASSC="+grassc)
	cmd.Stdout = outFile
	cmd.Stderr = errFile
	if err := cmd.Start(); err != nil {
		t.Fatalf("start grass watch: %v", err)
	}
	done := make(chan error, 1)
	finished := make(chan struct{})
	go func() {
		done <- cmd.Wait()
		close(finished)
	}()
	t.Cleanup(func() {
		select {
		case <-finished:
		default:
			cmd.Process.Kill()
			<-finished
		}
	})
	return cmd, outPath, errPath, done, finished
}

// waitWatchContent polls path until substr occurs at least count
// times, or fails with both streams shown.
func waitWatchContent(t *testing.T, path, otherPath, substr string, count int) string {
	t.Helper()
	deadline := time.Now().Add(60 * time.Second)
	for {
		raw, _ := os.ReadFile(path)
		if strings.Count(string(raw), substr) >= count {
			return string(raw)
		}
		if time.Now().After(deadline) {
			other, _ := os.ReadFile(otherPath)
			t.Fatalf("waiting for %d x %q in %s\n--- %s ---\n%s\n--- %s ---\n%s",
				count, substr, path, path, raw, otherPath, other)
		}
		time.Sleep(25 * time.Millisecond)
	}
}

func stopWatchBinary(t *testing.T, cmd *exec.Cmd, done chan error) {
	t.Helper()
	if err := cmd.Process.Signal(os.Interrupt); err != nil {
		t.Fatalf("SIGINT watch: %v", err)
	}
	select {
	case err := <-done:
		if err != nil {
			t.Fatalf("watch exit after Ctrl-C: %v, want clean 0", err)
		}
	case <-time.After(15 * time.Second):
		t.Fatal("watch did not exit after Ctrl-C")
	}
}

// TestWatchEndToEnd: real grassc — initial run, import edit
// reruns, compile error reported while watch stays alive, fix
// reruns, delete reports, restore reruns, Ctrl-C exits 0.
// Program output is alone on stdout; status is on stderr.
func TestWatchEndToEnd(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	writeFile(t, work, "lib.grass", "fn value() => 1\n")
	entry := writeFile(t, work, "main.grass",
		"import \"lib.grass\"\nfn main() { print(value()) }\n")
	cmd, outPath, errPath, done, _ := startWatchBinary(t, grass, grassc, work, entry)

	waitWatchContent(t, outPath, errPath, "1\n", 1)
	waitWatchContent(t, errPath, outPath, "grass watch: running", 1)

	// Editing a transitive import reruns.
	writeFile(t, work, "lib.grass", "fn value() => 2\n")
	waitWatchContent(t, outPath, errPath, "2\n", 1)

	// A compile error is reported and watch stays alive.
	writeFile(t, work, "main.grass",
		"import \"lib.grass\"\nfn main() { print(missing) }\n")
	waitWatchContent(t, errPath, outPath, "compile failed", 1)
	select {
	case err := <-done:
		t.Fatalf("watch exited on compile error: %v", err)
	default:
	}

	// Fixing it reruns with the new code.
	writeFile(t, work, "main.grass",
		"import \"lib.grass\"\nfn main() { print(value() + 10) }\n")
	waitWatchContent(t, outPath, errPath, "12\n", 1)

	// Deleting the entry reports; restoring reruns.
	if err := os.Remove(entry); err != nil {
		t.Fatal(err)
	}
	waitWatchContent(t, errPath, outPath, "compile failed", 2)
	writeFile(t, work, "main.grass", "fn main() { print(99) }\n")
	waitWatchContent(t, outPath, errPath, "99\n", 1)

	stopWatchBinary(t, cmd, done)
	stdout, _ := os.ReadFile(outPath)
	if strings.Contains(string(stdout), "grass watch:") {
		t.Fatalf("watch status leaked to stdout:\n%s", stdout)
	}
}

// TestWatchKillsRunningChild: a still-running program is killed
// (whole process group, grandchildren included) on change and on
// Ctrl-C, bounded by the grace, and the new code runs.
func TestWatchKillsRunningChild(t *testing.T) {
	// Process-group kill reaches a grandchild.
	work := t.TempDir()
	pidPath := filepath.Join(work, "grandchild.pid")
	shCmd := exec.Command("sh", "-c", "sleep 30 & echo $! > "+pidPath+"; wait")
	setProcessGroup(shCmd)
	if err := shCmd.Start(); err != nil {
		t.Fatalf("start sh: %v", err)
	}
	proc := &execWatchProc{cmd: shCmd, done: make(chan watchExit, 1)}
	go func() {
		_ = shCmd.Wait()
		proc.done <- watchExit{}
	}()
	var grandchild int
	deadline := time.Now().Add(10 * time.Second)
	for grandchild == 0 {
		if raw, err := os.ReadFile(pidPath); err == nil {
			grandchild, _ = strconv.Atoi(strings.TrimSpace(string(raw)))
		}
		if grandchild == 0 && time.Now().After(deadline) {
			t.Fatal("grandchild pid file never appeared")
		}
		time.Sleep(10 * time.Millisecond)
	}
	start := time.Now()
	proc.Stop(watchKillGrace)
	if elapsed := time.Since(start); elapsed > watchKillGrace+watchKillWait {
		t.Fatalf("Stop took %v, want bounded", elapsed)
	}
	deadline = time.Now().Add(5 * time.Second)
	for {
		if err := syscall.Kill(grandchild, 0); err != nil {
			break // gone (ESRCH) or not ours to signal: either way dead
		}
		if time.Now().After(deadline) {
			t.Fatalf("grandchild %d survived group kill", grandchild)
		}
		time.Sleep(10 * time.Millisecond)
	}

	// End to end: a sleeping Grass program is replaced on edit.
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	entry := writeFile(t, work, "main.grass",
		"fn main() { print(\"start1\")\n while true { x := sleep_ms(1000) } }\n")
	cmd, outPath, errPath, done, _ := startWatchBinary(t, grass, grassc, work, entry)
	waitWatchContent(t, outPath, errPath, "start1\n", 1)
	writeFile(t, work, "main.grass",
		"fn main() { print(\"start2\")\n while true { x := sleep_ms(1000) } }\n")
	waitWatchContent(t, outPath, errPath, "start2\n", 1)
	stopStart := time.Now()
	stopWatchBinary(t, cmd, done)
	if elapsed := time.Since(stopStart); elapsed > 10*time.Second {
		t.Fatalf("Ctrl-C with running child took %v", elapsed)
	}
	waitWatchContent(t, errPath, outPath, "grass watch: stopping", 1)
}

// TestWatchImportSymlinkRepoint (v3.25.1 MEDIUM): repointing
// an import symlink reruns. deps reports canonical paths
// only, so the old target stayed watched (unchanged) and the
// stale program kept running. The unresolved import path and
// its resolved identity are part of the watched state, so a
// repoint is a change even to identical bytes (a symlinked
// directory repoint can change nested imports that way).
func TestWatchImportSymlinkRepoint(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	for dir, value := range map[string]string{"a": "1", "b": "2"} {
		sub := filepath.Join(work, dir)
		if err := os.MkdirAll(sub, 0o755); err != nil {
			t.Fatal(err)
		}
		writeFile(t, sub, "lib.grass", "fn value() => "+value+"\n")
	}
	// Identical bytes, different target: state must differ.
	writeFile(t, work, "same1.grass", "fn value() => 1\n")
	writeFile(t, work, "same2.grass", "fn value() => 1\n")
	sameLink := filepath.Join(work, "same.grass")
	if err := os.Symlink("same1.grass", sameLink); err != nil {
		t.Fatal(err)
	}
	before := watchFileState(sameLink)
	if err := os.Remove(sameLink); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink("same2.grass", sameLink); err != nil {
		t.Fatal(err)
	}
	if watchFileState(sameLink) == before {
		t.Fatalf("identical-content repoint kept state %q", before)
	}
	link := filepath.Join(work, "lib.grass")
	if err := os.Symlink(filepath.Join("a", "lib.grass"), link); err != nil {
		t.Fatal(err)
	}
	entry := writeFile(t, work, "main.grass",
		"import \"lib.grass\"\nfn main() { print(value()) }\n")
	cmd, outPath, errPath, done, _ := startWatchBinary(t, grass, grassc, work, entry)
	waitWatchContent(t, outPath, errPath, "1\n", 1)

	if err := os.Remove(link); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(filepath.Join("b", "lib.grass"), link); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(20 * time.Second)
	for {
		raw, _ := os.ReadFile(outPath)
		if strings.Contains(string(raw), "2\n") {
			break
		}
		if time.Now().After(deadline) {
			errRaw, _ := os.ReadFile(errPath)
			t.Fatalf("symlink repoint never reran; stdout=%q stderr=%q", raw, errRaw)
		}
		time.Sleep(25 * time.Millisecond)
	}
	stopWatchBinary(t, cmd, done)
}

// TestWatchKillReachesExecChild (v3.25.1 MEDIUM): a program
// blocked in exec() — the child, and the child's own sleep —
// dies when watch reruns. The exec runtime used to put its
// child in its own process group, outside the group watch
// kills, orphaning it to init.
func TestWatchKillReachesExecChild(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	pidPath := filepath.Join(work, "exec-child.pid")
	entry := writeFile(t, work, "main.grass",
		"fn main() {\n"+
			"    r := exec(\"sh\", [\"-c\", \"echo $$ > "+pidPath+"; sleep 30\"])\n"+
			"    print(\"exec-done\")\n}\n")
	cmd, outPath, errPath, done, _ := startWatchBinary(t, grass, grassc, work, entry)
	child := waitPidFile(t, pidPath)
	t.Cleanup(func() { _ = syscall.Kill(child, syscall.SIGKILL) })

	writeFile(t, work, "main.grass", "fn main() { print(\"changed\") }\n")
	waitWatchContent(t, outPath, errPath, "changed\n", 1)
	waitPidDead(t, child, "exec child survived watch rerun")
	stopWatchBinary(t, cmd, done)
}

// TestWatchKillReachesTermTrappingGrandchild (v3.25.2
// MEDIUM): depth-2 — the exec child's own child traps
// SIGTERM. The leader and the exec child die on the group
// SIGTERM, so Stop used to return on the leader's exit
// before ever sending the group SIGKILL, orphaning the
// grandchild to init on rerun and on watch SIGTERM alike.
// Stop must escalate until the whole group is gone. The
// same remainder rule covers a program that exits on its
// own leaving a trapping grandchild behind, and a managed
// command (test/REPL/lsp shape) whose leader exits first.
func TestWatchKillReachesTermTrappingGrandchild(t *testing.T) {
	work := t.TempDir()
	grass := buildGrass(t, work)
	grassc := findGrasscForTest(t)
	grandPid := filepath.Join(work, "grandchild.pid")
	spawn := "sh -c 'trap \\\"\\\" TERM; echo $$ > " + grandPid +
		"; while true; do sleep 1; done' & sleep 30"
	entry := writeFile(t, work, "main.grass",
		"fn main() {\n"+
			"    r := exec(\"sh\", [\"-c\", \""+spawn+"\"])\n"+
			"    print(\"exec-done\")\n}\n")
	cmd, outPath, errPath, done, _ := startWatchBinary(t, grass, grassc, work, entry)
	grand := waitPidFile(t, grandPid)
	t.Cleanup(func() { _ = syscall.Kill(grand, syscall.SIGKILL) })

	// Rerun: the grandchild must not survive it.
	writeFile(t, work, "main.grass", "fn main() { print(\"changed\") }\n")
	waitWatchContent(t, outPath, errPath, "changed\n", 1)
	waitPidDead(t, grand, "TERM-trapping grandchild survived watch rerun")
	stopWatchBinary(t, cmd, done)

	// Natural exit leaving a trapping grandchild: watch
	// reaps the remainder instead of orphaning it.
	if err := os.Remove(grandPid); err != nil {
		t.Fatal(err)
	}
	// The outer shell waits for the pid file before
	// exiting: without that handshake, under suite load
	// the leader can exit and watch's group TERM can
	// land before the grandchild is even scheduled to
	// install its trap and write the pid.
	writeFile(t, work, "main.grass",
		"fn main() {\n"+
			"    r := exec(\"sh\", [\"-c\", \"sh -c 'trap \\\"\\\" TERM; echo $$ > "+
			grandPid+"; while true; do sleep 1; done' >/dev/null 2>&1 & "+
			"while [ ! -s "+grandPid+" ]; do sleep 1; done; echo spawned\"])\n"+
			"    print(\"main-done\")\n}\n")
	cmd, outPath, errPath, done, _ = startWatchBinary(t, grass, grassc, work, entry)
	grand = waitPidFile(t, grandPid)
	t.Cleanup(func() { _ = syscall.Kill(grand, syscall.SIGKILL) })
	waitWatchContent(t, outPath, errPath, "main-done\n", 1)
	waitPidDead(t, grand, "TERM-trapping grandchild survived program exit")
	stopWatchBinary(t, cmd, done)
}

// waitPidFile polls for a pid written by a spawned child.
// The bound matches waitWatchContent's: under parallel
// suite load a compile can take well past 20s on a
// small machine, and the pid only appears after it.
func waitPidFile(t *testing.T, path string) int {
	t.Helper()
	deadline := time.Now().Add(60 * time.Second)
	for {
		if raw, err := os.ReadFile(path); err == nil {
			if pid, err := strconv.Atoi(strings.TrimSpace(string(raw))); err == nil && pid > 0 {
				return pid
			}
		}
		if time.Now().After(deadline) {
			t.Fatalf("pid file %s never appeared", path)
		}
		time.Sleep(25 * time.Millisecond)
	}
}

// waitPidDead polls until pid is gone (ESRCH) or fails.
// The bound covers the kill grace plus suite-load
// scheduling delay, not just the grace itself.
func waitPidDead(t *testing.T, pid int, msg string) {
	t.Helper()
	deadline := time.Now().Add(30 * time.Second)
	for {
		if err := syscall.Kill(pid, 0); err != nil {
			return
		}
		if time.Now().After(deadline) {
			t.Fatalf("%s: pid %d still alive", msg, pid)
		}
		time.Sleep(25 * time.Millisecond)
	}
}
