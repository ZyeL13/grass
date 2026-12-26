package main

// Tests for the contract verifier (v3.18, contract.go).
// The preview path is exercised in-process through
// runVerifyContract with injected streams (the
// yes-gate needs a terminal fact, not a pty), plus
// the shipped example file end to end.

import (
	"encoding/hex"
	"os"
	"path/filepath"
	"strings"
	"testing"
)

func TestKeccak256Vectors(t *testing.T) {
	// Known Keccak-256 vectors (legacy padding, not
	// NIST SHA3): empty and "abc" are the published
	// values; the a*135/136/200 rows pin the padding
	// edge and multi-block absorb, cross-checked
	// against an independent implementation.
	cases := []struct {
		in   []byte
		want string
	}{
		{nil, "c5d2460186f7233c927e7db2dcc703c0e500b653ca82273b7bfad8045d85a470"},
		{[]byte("abc"), "4e03657aea45a94fc7d47ba826c8d667c0d1e6e33a64a036ec44f58fa12d6c45"},
		{[]byte(strings.Repeat("a", 135)), "34367dc248bbd832f4e3e69dfaac2f92638bd0bbd18f2912ba4ef454919cf446"},
		{[]byte(strings.Repeat("a", 136)), "a6c4d403279fe3e0af03729caada8374b5ca54d8065329a3ebcaeb4b60aa386e"},
		{[]byte(strings.Repeat("a", 200)), "96ea54061def936c4be90b518992fdc6f12f535068a256229aca54267b4d084d"},
	}
	for _, c := range cases {
		got := keccak256(c.in)
		if hex.EncodeToString(got[:]) != c.want {
			t.Errorf("keccak256(len %d) = %x, want %s", len(c.in), got, c.want)
		}
	}
	// Well-known ERC-20 selectors.
	for sig, want := range map[string]string{
		"transfer(address,uint256)": "a9059cbb",
		"approve(address,uint256)":  "095ea7b3",
		"balanceOf(address)":        "70a08231",
	} {
		h := keccak256([]byte(sig))
		if hex.EncodeToString(h[:4]) != want {
			t.Errorf("selector %s = %x, want %s", sig, h[:4], want)
		}
	}
}

const contractTo = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed"

func previewJSON(body string) string {
	return `{"chain_id":56,"to":"` + contractTo + `","value_wei":"0",` + body + `}`
}

func runPreview(t *testing.T, content string, args ...string) (int, string, string) {
	t.Helper()
	dir := t.TempDir()
	file := writeFile(t, dir, "preview.json", content)
	full := append([]string{}, args...)
	full = append(full, file)
	var stdout, stderr strings.Builder
	code := runVerifyContract(full, strings.NewReader(""), &stdout, &stderr, false)
	return code, stdout.String(), stderr.String()
}

func TestVerifyContractPreviewValid(t *testing.T) {
	// Full dynamic-type preview with value, codehash
	// match and every supported type family.
	code := "0x6080604052348015600f57600080fd5b50"
	codeHash := keccak256(mustHex(t, code))
	body := `"value_wei":"1500000000000000000",` +
		`"function":"configure(address,bool,int128,bytes32,bytes,string,uint256[],uint8[2])",` +
		`"args":["0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",true,"-42",` +
		`"0x00000000000000000000000000000000000000000000000000000000000000ff",` +
		`"0xdeadbeef","hello grass",["1","2","3"],["7","8"]],` +
		`"gas_limit":200000,"deployed_code":"` + code + `",` +
		`"expected_codehash":"0x` + hex.EncodeToString(codeHash[:]) + `"`
	content := `{"chain_id":56,"to":"` + contractTo + `",` + body + `}`
	exit, stdout, stderr := runPreview(t, content, "--yes")
	if exit != 0 {
		t.Fatalf("exit=%d stderr=%s\nstdout=%s", exit, stderr, stdout)
	}
	for _, want := range []string{
		"chain_id: 56 (BNB Smart Chain)",
		"to: " + contractTo + " (EIP-55 checksummed)",
		"value_wei: 1500000000000000000",
		"value_ether: 1.5",
		"function: configure(address,bool,int128,bytes32,bytes,string,uint256[],uint8[2])",
		"[2] int128 -42",
		"[5] string \"hello grass\"",
		"[6] uint256[] [1, 2, 3]",
		"[7] uint8[2] [7, 8]",
		"codehash: 0x" + hex.EncodeToString(codeHash[:]) + " (matches supplied deployed_code)",
		"value is non-zero",
		"PREVIEW ONLY — not signed, not sent",
	} {
		if !strings.Contains(stdout, want) {
			t.Errorf("preview missing %q:\n%s", want, stdout)
		}
	}
	// Calldata-only: selector shown unverified, warned.
	exit, stdout, _ = runPreview(t, previewJSON(`"calldata":"0xa9059cbb000000000000000000000000fb6916095ca1df60bb79ce92ce3ea74c37c5d35900000000000000000000000000000000000000000000000000000000000f4240"`), "--yes")
	if exit != 0 || !strings.Contains(stdout, "selector: 0xa9059cbb (unverified)") ||
		!strings.Contains(stdout, "function not named") {
		t.Errorf("calldata-only exit=%d:\n%s", exit, stdout)
	}
	// Plain transfer: no function, no calldata.
	exit, stdout, _ = runPreview(t, `{"chain_id":1,"to":"`+contractTo+`","value_wei":"1000000000000000000"}`, "--yes")
	if exit != 0 || !strings.Contains(stdout, "plain value transfer") ||
		!strings.Contains(stdout, "value_ether: 1\n") {
		t.Errorf("plain transfer exit=%d:\n%s", exit, stdout)
	}
	// The shipped example verifies end to end.
	var out, errOut strings.Builder
	exit = runVerifyContract(
		[]string{"--yes", filepath.Join("..", "..", "examples", "contract-preview.json")},
		strings.NewReader(""), &out, &errOut, false)
	if exit != 0 || !strings.Contains(out.String(), "selector: 0xa9059cbb") ||
		!strings.Contains(out.String(), "warnings: (none)") {
		t.Errorf("example exit=%d stderr=%s:\n%s", exit, errOut.String(), out.String())
	}
}

func mustHex(t *testing.T, s string) []byte {
	t.Helper()
	raw, err := hex.DecodeString(strings.TrimPrefix(s, "0x"))
	if err != nil {
		t.Fatal(err)
	}
	return raw
}

func TestVerifyContractDecodeCalldata(t *testing.T) {
	// function + calldata, no args: arguments are
	// decoded canonically and shown.
	calldata := "0xa9059cbb" +
		"000000000000000000000000fb6916095ca1df60bb79ce92ce3ea74c37c5d359" +
		"00000000000000000000000000000000000000000000000000000000000f4240"
	exit, stdout, stderr := runPreview(t,
		previewJSON(`"function":"transfer(address,uint256)","calldata":"`+calldata+`"`), "--yes")
	if exit != 0 {
		t.Fatalf("exit=%d stderr=%s", exit, stderr)
	}
	for _, want := range []string{
		"[0] address 0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
		"[1] uint256 1000000",
		"calldata: 68 bytes",
	} {
		if !strings.Contains(stdout, want) {
			t.Errorf("decoded preview missing %q:\n%s", want, stdout)
		}
	}
	// Round-trip every supported type through
	// encode -> decode -> encode, byte-identical.
	_, types, err := parseSignature("f(address,bool,uint8,int8,bytes2,bytes,string,uint256[],bool[2])")
	if err != nil {
		t.Fatal(err)
	}
	rawArgs := []any{
		contractTo, true, "255", "-128", "0xabcd", "0x", "",
		[]any{}, []any{true, false},
	}
	values := make([]any, len(types))
	for i, ty := range types {
		v, err := convertArg(rawArgs[i], ty, "arg")
		if err != nil {
			t.Fatal(err)
		}
		values[i] = v
	}
	encoded := encodeABI(values, types)
	decoded, err := decodeABI(encoded, types)
	if err != nil {
		t.Fatal(err)
	}
	if again := encodeABI(decoded, types); hex.EncodeToString(again) != hex.EncodeToString(encoded) {
		t.Errorf("round-trip mismatch:\n%x\n%x", encoded, again)
	}
}

func TestVerifyContractRejects(t *testing.T) {
	transferArgs := `"function":"transfer(address,uint256)","args":["0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359","1000000"]`
	cases := []struct {
		name    string
		content string
		want    string
	}{
		{"bad checksum", `{"chain_id":56,"to":"0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAeD","value_wei":"0"}`, "bad EIP-55 checksum"},
		{"zero address", `{"chain_id":56,"to":"0x0000000000000000000000000000000000000000","value_wei":"0"}`, "zero address"},
		{"value float", `{"chain_id":56,"to":"` + contractTo + `","value_wei":"1.5"}`, "plain decimal"},
		{"value hex", `{"chain_id":56,"to":"` + contractTo + `","value_wei":"0x10"}`, "plain decimal"},
		{"value leading zero", `{"chain_id":56,"to":"` + contractTo + `","value_wei":"007"}`, "leading zero"},
		{"value overflow", `{"chain_id":56,"to":"` + contractTo + `","value_wei":"115792089237316195423570985008687907853269984665640564039457584007913129639936"}`, "overflows uint256"},
		{"value missing", `{"chain_id":56,"to":"` + contractTo + `"}`, "value_wei is required"},
		{"chain float", `{"chain_id":56.0,"to":"` + contractTo + `","value_wei":"0"}`, "plain integer"},
		{"chain zero", `{"chain_id":0,"to":"` + contractTo + `","value_wei":"0"}`, "above 0"},
		{"selector mismatch", previewJSON(`"function":"transfer(address,uint256)","calldata":"0x095ea7b3000000000000000000000000fb6916095ca1df60bb79ce92ce3ea74c37c5d35900000000000000000000000000000000000000000000000000000000000f4240"`), "does not match function"},
		{"calldata args mismatch", previewJSON(transferArgs + `,"calldata":"0xa9059cbb000000000000000000000000fb6916095ca1df60bb79ce92ce3ea74c37c5d35900000000000000000000000000000000000000000000000000000000000f4241"`), "does not match function+args"},
		{"non-canonical padding", previewJSON(`"function":"transfer(address,uint256)","calldata":"0xa9059cbbff0000000000000000000000fb6916095ca1df60bb79ce92ce3ea74c37c5d35900000000000000000000000000000000000000000000000000000000000f4240"`), "non-zero address padding"},
		{"trailing calldata", previewJSON(`"function":"balanceOf(address)","calldata":"0x70a08231000000000000000000000000fb6916095ca1df60bb79ce92ce3ea74c37c5d35900"`), "trailing bytes"},
		{"secret top", previewJSON(`"private_key":"0xabc"`), "secret material"},
		{"secret nested", previewJSON(`"function":"f(string)","args":[{"seed_phrase":"x"}]`), "secret material"},
		{"password field", previewJSON(`"password":"hunter2"`), "secret material"},
		{"unknown field", previewJSON(`"note":"hi"`), "unknown field"},
		{"trailing garbage", previewJSON(`"gas_limit":60000`) + " {}", "trailing data"},
		{"duplicate key", `{"chain_id":56,"chain_id":1,"to":"` + contractTo + `","value_wei":"0"}`, "duplicate field"},
		{"tuple unsupported", previewJSON(`"function":"f((address,uint256))","args":[]`), "tuples"},
		{"uint alias", previewJSON(`"function":"transfer(address,uint)","args":["` + contractTo + `","1"]`), "not canonical"},
		{"nested array", previewJSON(`"function":"f(uint256[][])","args":[[]]`), "nested arrays"},
		{"uint as number", previewJSON(`"function":"f(uint256)","args":[1000000]`), "decimal string"},
		{"uint8 overflow", previewJSON(`"function":"f(uint8)","args":["256"]`), "does not fit"},
		{"int8 overflow", previewJSON(`"function":"f(int8)","args":["128"]`), "does not fit"},
		{"args without function", previewJSON(`"args":[]`), "without function"},
		{"short calldata", previewJSON(`"calldata":"0xa905"`), "4-byte selector"},
		{"gas below intrinsic", previewJSON(transferArgs + `,"gas_limit":21000`), "intrinsic minimum"},
		{"gas absurd", previewJSON(`"gas_limit":999999999`), "sanity limit"},
		{"codehash mismatch", previewJSON(`"deployed_code":"0x6000","expected_codehash":"0x0000000000000000000000000000000000000000000000000000000000000000"`), "not the expected_codehash"},
		{"sig spaces", previewJSON(`"function":"transfer(address, uint256)","args":[]`), "must not contain spaces"},
	}
	for _, c := range cases {
		exit, stdout, stderr := runPreview(t, c.content, "--yes")
		if exit != 1 {
			t.Errorf("%s: exit=%d, want 1\nstdout=%s\nstderr=%s", c.name, exit, stdout, stderr)
			continue
		}
		if !strings.Contains(stderr, c.want) {
			t.Errorf("%s: stderr %q missing %q", c.name, stderr, c.want)
		}
		if strings.Contains(stdout, "PREVIEW ONLY") {
			t.Errorf("%s: verdict printed on failure:\n%s", c.name, stdout)
		}
	}
	// Oversize file: bounded reader refuses before parse.
	big := `{"chain_id":56,"to":"` + contractTo + `","value_wei":"0","function":"f(string)","args":["` +
		strings.Repeat("a", contractFileCap) + `"]}`
	exit, _, stderr := runPreview(t, big, "--yes")
	if exit != 1 || !strings.Contains(stderr, "too large") {
		t.Errorf("oversize exit=%d stderr=%s", exit, stderr)
	}
}

func TestVerifyContractYesGate(t *testing.T) {
	dir := t.TempDir()
	file := writeFile(t, dir, "preview.json",
		previewJSON(`"function":"transfer(address,uint256)","args":["0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359","1000000"],"gas_limit":60000`))
	// Learn the token from a --yes run's preview.
	var out, errOut strings.Builder
	if code := runVerifyContract([]string{"--yes", file}, strings.NewReader(""), &out, &errOut, false); code != 0 {
		t.Fatalf("--yes exit=%d stderr=%s", code, errOut.String())
	}
	hashLine := ""
	for _, line := range strings.Split(out.String(), "\n") {
		if strings.HasPrefix(line, "calldata_hash: 0x") {
			hashLine = strings.TrimPrefix(line, "calldata_hash: 0x")
		}
	}
	if len(hashLine) != 64 {
		t.Fatalf("no calldata_hash in preview:\n%s", out.String())
	}
	token := hashLine[58:]
	// Terminal + correct token: acknowledged.
	out.Reset()
	errOut.Reset()
	if code := runVerifyContract([]string{file}, strings.NewReader(token+"\n"), &out, &errOut, true); code != 0 ||
		!strings.Contains(out.String(), "PREVIEW ONLY") {
		t.Errorf("tty correct token exit=%d stderr=%s", code, errOut.String())
	}
	// Terminal + wrong token: refused, preview shown,
	// no verdict.
	out.Reset()
	errOut.Reset()
	if code := runVerifyContract([]string{file}, strings.NewReader("000000\n"), &out, &errOut, true); code != 1 ||
		strings.Contains(out.String(), "PREVIEW ONLY") ||
		!strings.Contains(out.String(), "contract preview") {
		t.Errorf("tty wrong token exit=%d stdout=%s", code, out.String())
	}
	// Terminal + EOF: refused.
	out.Reset()
	errOut.Reset()
	if code := runVerifyContract([]string{file}, strings.NewReader(""), &out, &errOut, true); code != 1 {
		t.Errorf("tty EOF exit=%d, want 1", code)
	}
	// Non-terminal without --yes: refused even with
	// the right token piped in.
	out.Reset()
	errOut.Reset()
	if code := runVerifyContract([]string{file}, strings.NewReader(token+"\n"), &out, &errOut, false); code != 1 ||
		!strings.Contains(errOut.String(), "refusing to confirm") {
		t.Errorf("non-tty exit=%d stderr=%s", code, errOut.String())
	}
	// Usage shapes exit 2.
	for _, args := range [][]string{{}, {"--bogus", file}, {file, file}} {
		out.Reset()
		errOut.Reset()
		if code := runVerifyContract(args, strings.NewReader(""), &out, &errOut, false); code != 2 {
			t.Errorf("usage %v exit=%d, want 2", args, code)
		}
	}
}

func TestVerifyContractNeverSignsOrNetworks(t *testing.T) {
	// The command's source carries no network, exec or
	// file-writing surface: preview-only is a property
	// of the code, not a promise in the output.
	src, err := os.ReadFile("contract.go")
	if err != nil {
		t.Fatal(err)
	}
	for _, banned := range []string{
		`"net`, `"os/exec"`, "exec.Command", "http.",
		"os.WriteFile", "os.Create", "os.OpenFile",
		"Dial", "Listen",
	} {
		if strings.Contains(string(src), banned) {
			t.Errorf("contract.go contains banned surface %q", banned)
		}
	}
	// Running it creates no files beside the preview.
	dir := t.TempDir()
	file := writeFile(t, dir, "preview.json", previewJSON(`"gas_limit":21000`))
	var out, errOut strings.Builder
	if code := runVerifyContract([]string{"--yes", file}, strings.NewReader(""), &out, &errOut, false); code != 0 {
		t.Fatalf("exit=%d stderr=%s", code, errOut.String())
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	if len(entries) != 1 || entries[0].Name() != "preview.json" {
		t.Errorf("verify-contract left files behind: %v", entries)
	}
	// --quiet never suppresses the safety surface.
	out.Reset()
	errOut.Reset()
	if code := runVerifyContract([]string{"--quiet", "--yes", file}, strings.NewReader(""), &out, &errOut, false); code != 0 ||
		!strings.Contains(out.String(), "contract preview") ||
		!strings.Contains(out.String(), "PREVIEW ONLY") {
		t.Errorf("--quiet exit=%d stdout=%s", code, out.String())
	}
	style = styleOpts{}
}
