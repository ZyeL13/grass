package main

// Contract verifier (v3.18): `grass verify-contract
// <preview.json> [--yes]` is a read-only, offline
// preview of a proposed EVM contract call. It exists
// so a call drafted by an agent (or copied from a
// post) can be checked byte-for-byte before a human
// takes it to a wallet: chain, target, value,
// selector, arguments and calldata are validated and
// shown, and the human must acknowledge the exact
// calldata hash before the verdict prints.
//
// Safety shape, stated plainly: this command NEVER
// signs and NEVER sends. There is no wallet, no
// private-key/seed/password handling (input carrying
// secret-looking fields is refused loudly), no RPC
// and no network code path at all — verification is
// deterministic over the supplied file only. What it
// cannot know offline it says: whether the target
// really has the supplied code, whether the chain id
// names the chain the user thinks, whether the call
// would succeed or what it would do. Source
// verification, simulation and broadcast are rejected
// scope, not missing flags.
//
// Input is one strict JSON object in a bounded
// regular file (256 KiB): unknown fields, duplicate
// keys and trailing data are errors. Fields:
// chain_id (integer > 0), to (EVM address; mixed-case
// must carry a valid EIP-55 checksum, the zero
// address is refused), value_wei (canonical decimal
// string, < 2^256), function + args and/or calldata
// (0x hex; when both are given they must agree
// exactly), gas_limit (optional), expected_codehash
// and deployed_code (optional; compared locally when
// both are supplied). ABI subset: address, bool,
// uintN/intN (N = 8..256 step 8, canonical names
// only), bytesN (1..32), bytes, string, and one
// dimensional arrays (dynamic or fixed) of static
// element types. Tuples, nested arrays and arrays of
// dynamic types are refused, never guessed. Decoding
// supplied calldata is canonical-only: offsets,
// lengths and padding must be exactly what the
// encoder would produce, or verification fails.
//
// Keccak-256 is implemented here in pure Go (the CLI
// is standard-library only; golang.org/x/crypto is
// not vendored) and pinned by known test vectors.
//
// Exit codes: 0 preview acknowledged, 1 verification
// failed or acknowledgement refused, 2 usage. The
// preview always prints in full, plain and
// deterministic, piped or not: --quiet/--pretty are
// accepted for CLI consistency but never suppress or
// restyle a safety surface. Acknowledgement is typing
// the last 6 hex characters of the calldata hash on
// a terminal, or an explicit --yes for scripts; a
// non-terminal without --yes is refused. Either way
// the verdict is the same: preview only.

import (
	"bufio"
	"bytes"
	"encoding/hex"
	"encoding/json"
	"fmt"
	"io"
	"math/big"
	"math/bits"
	"os"
	"strconv"
	"strings"
	"unicode/utf8"
)

const (
	contractFileCap     = 256 * 1024
	contractCalldataCap = 32 * 1024
	contractCodeCap     = 24576 // EIP-170 deployed-code limit
	contractArgsCap     = 64
	contractArrayCap    = 256
	contractStringCap   = 4096
	contractBytesCap    = 8192
	contractSigCap      = 512
	contractGasCap      = 30_000_000
)

// ---- Keccak-256 (legacy Keccak padding 0x01, not
// NIST SHA3's 0x06; rate 1088, capacity 512).

var keccakRC = [24]uint64{
	0x0000000000000001, 0x0000000000008082, 0x800000000000808a,
	0x8000000080008000, 0x000000000000808b, 0x0000000080000001,
	0x8000000080008081, 0x8000000000008009, 0x000000000000008a,
	0x0000000000000088, 0x0000000080008009, 0x000000008000000a,
	0x000000008000808b, 0x800000000000008b, 0x8000000000008089,
	0x8000000000008003, 0x8000000000008002, 0x8000000000000080,
	0x000000000000800a, 0x800000008000000a, 0x8000000080008081,
	0x8000000000008080, 0x0000000080000001, 0x8000000080008008,
}

// keccakRot[x+5y] is the rho rotation offset.
var keccakRot = [25]int{
	0, 1, 62, 28, 27,
	36, 44, 6, 55, 20,
	3, 10, 43, 25, 39,
	41, 45, 15, 21, 8,
	18, 2, 61, 56, 14,
}

func keccakF1600(a *[25]uint64) {
	for _, rc := range keccakRC {
		// Theta.
		var c, d [5]uint64
		for x := 0; x < 5; x++ {
			c[x] = a[x] ^ a[x+5] ^ a[x+10] ^ a[x+15] ^ a[x+20]
		}
		for x := 0; x < 5; x++ {
			d[x] = c[(x+4)%5] ^ bits.RotateLeft64(c[(x+1)%5], 1)
		}
		for i := range a {
			a[i] ^= d[i%5]
		}
		// Rho + Pi.
		var b [25]uint64
		for x := 0; x < 5; x++ {
			for y := 0; y < 5; y++ {
				b[y+5*((2*x+3*y)%5)] = bits.RotateLeft64(a[x+5*y], keccakRot[x+5*y])
			}
		}
		// Chi.
		for y := 0; y < 5; y++ {
			for x := 0; x < 5; x++ {
				a[x+5*y] = b[x+5*y] ^ (^b[(x+1)%5+5*y] & b[(x+2)%5+5*y])
			}
		}
		// Iota.
		a[0] ^= rc
	}
}

func keccak256(data []byte) [32]byte {
	const rate = 136
	var state [25]uint64
	absorb := func(block []byte) {
		for i, v := range block {
			state[i/8] ^= uint64(v) << (8 * (uint(i) % 8))
		}
		keccakF1600(&state)
	}
	for len(data) >= rate {
		absorb(data[:rate])
		data = data[rate:]
	}
	var block [rate]byte
	copy(block[:], data)
	block[len(data)] = 0x01
	block[rate-1] |= 0x80
	absorb(block[:])
	var out [32]byte
	for i := range out {
		out[i] = byte(state[i/8] >> (8 * (uint(i) % 8)))
	}
	return out
}

// ---- Input shape.

type contractInput struct {
	ChainID          *json.Number `json:"chain_id"`
	To               *string      `json:"to"`
	ValueWei         *string      `json:"value_wei"`
	Function         *string      `json:"function"`
	Args             []any        `json:"args"`
	Calldata         *string      `json:"calldata"`
	GasLimit         *json.Number `json:"gas_limit"`
	ExpectedCodehash *string      `json:"expected_codehash"`
	DeployedCode     *string      `json:"deployed_code"`
}

// secretKey reports whether a JSON object key looks
// like secret material. This tool never handles keys,
// seeds or passwords; their presence means the file
// was not meant for a preview tool, and the refusal
// says so instead of a bare unknown-field error.
func secretKey(key string) bool {
	norm := strings.NewReplacer("_", "", "-", "", " ", "").Replace(strings.ToLower(key))
	switch norm {
	case "key", "pk", "sk", "privkey":
		return true
	}
	for _, bad := range []string{
		"privatekey", "seed", "mnemonic", "password",
		"passphrase", "secret", "keystore", "apikey",
		"accesstoken", "authtoken", "signingkey",
		"walletkey", "xprv", "entropy",
	} {
		if strings.Contains(norm, bad) {
			return true
		}
	}
	return false
}

// scanContractJSON walks the raw JSON once before the
// strict decode: the top value must be one object,
// duplicate keys at any level are refused (the
// decoder would silently keep the last), secret-
// looking keys are refused loudly, and nesting is
// bounded. Trailing data after the value is refused.
func scanContractJSON(raw []byte) error {
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	tok, err := dec.Token()
	if err != nil {
		return fmt.Errorf("not valid JSON: %v", err)
	}
	if d, ok := tok.(json.Delim); !ok || d != '{' {
		return fmt.Errorf("preview must be one JSON object")
	}
	if err := scanContractObject(dec, 1); err != nil {
		return err
	}
	if _, err := dec.Token(); err != io.EOF {
		return fmt.Errorf("trailing data after the JSON object")
	}
	return nil
}

func scanContractObject(dec *json.Decoder, depth int) error {
	if depth > 32 {
		return fmt.Errorf("JSON nesting too deep (limit 32)")
	}
	seen := map[string]bool{}
	for dec.More() {
		tok, err := dec.Token()
		if err != nil {
			return fmt.Errorf("not valid JSON: %v", err)
		}
		key, ok := tok.(string)
		if !ok {
			return fmt.Errorf("not valid JSON: object key is not a string")
		}
		if secretKey(key) {
			return fmt.Errorf("refusing: field %q looks like secret material; this tool never handles private keys, seeds or passwords — remove it and keep secrets in your wallet", key)
		}
		// Case variants are duplicates too (v3.25.2
		// LOW): the struct decoder would read
		// "Chain_Id" and "chain_id" as one field,
		// last-wins.
		if seen[foldJSONKey(key)] {
			return fmt.Errorf("duplicate field %q", key)
		}
		seen[foldJSONKey(key)] = true
		if err := scanContractValue(dec, depth); err != nil {
			return err
		}
	}
	if _, err := dec.Token(); err != nil { // closing }
		return fmt.Errorf("not valid JSON: %v", err)
	}
	return nil
}

func scanContractValue(dec *json.Decoder, depth int) error {
	tok, err := dec.Token()
	if err != nil {
		return fmt.Errorf("not valid JSON: %v", err)
	}
	d, ok := tok.(json.Delim)
	if !ok {
		return nil // scalar
	}
	switch d {
	case '{':
		return scanContractObject(dec, depth+1)
	case '[':
		if depth > 32 {
			return fmt.Errorf("JSON nesting too deep (limit 32)")
		}
		for dec.More() {
			if err := scanContractValue(dec, depth+1); err != nil {
				return err
			}
		}
		if _, err := dec.Token(); err != nil {
			return fmt.Errorf("not valid JSON: %v", err)
		}
		return nil
	default:
		return fmt.Errorf("not valid JSON: unexpected %q", string(d))
	}
}

// ---- Scalar field validation.

func parseChainID(n *json.Number) (uint64, error) {
	s := n.String()
	// Canonical unsigned decimal only: no sign, no
	// fraction, no exponent, no leading zeros. A float
	// chain id is a drafting bug, not a chain.
	if s == "" || len(s) > 20 {
		return 0, fmt.Errorf("chain_id %q is not a valid chain id", s)
	}
	for _, c := range s {
		if c < '0' || c > '9' {
			return 0, fmt.Errorf("chain_id %q must be a plain integer", s)
		}
	}
	if len(s) > 1 && s[0] == '0' {
		return 0, fmt.Errorf("chain_id %q has a leading zero", s)
	}
	v, err := strconv.ParseUint(s, 10, 64)
	if err != nil || v == 0 {
		return 0, fmt.Errorf("chain_id %q must be an integer above 0", s)
	}
	return v, nil
}

// chainName is display only; the id is the fact. An
// unlisted id is shown as unverified rather than
// guessed — offline, the name cannot be checked.
func chainName(id uint64) string {
	switch id {
	case 1:
		return "Ethereum"
	case 10:
		return "OP Mainnet"
	case 56:
		return "BNB Smart Chain"
	case 97:
		return "BNB Smart Chain testnet"
	case 137:
		return "Polygon"
	case 8453:
		return "Base"
	case 42161:
		return "Arbitrum One"
	case 11155111:
		return "Sepolia testnet"
	}
	return ""
}

// parseAddress validates an EVM address. Mixed-case
// must carry a valid EIP-55 checksum; all-lower or
// all-upper is accepted as unchecksummed (the caller
// warns). The zero address is refused for the target
// (fail-closed: a preview aimed at 0x000...0 is a
// drafting bug, not a call) and allowed-but-warned
// for arguments.
func parseAddress(s string, what string) (addr [20]byte, checksummed bool, err error) {
	if len(s) != 42 || !strings.HasPrefix(s, "0x") {
		return addr, false, fmt.Errorf("%s %q is not an EVM address (want 0x + 40 hex)", what, s)
	}
	hexPart := s[2:]
	raw, derr := hex.DecodeString(hexPart)
	if derr != nil || len(raw) != 20 {
		return addr, false, fmt.Errorf("%s %q is not an EVM address (want 0x + 40 hex)", what, s)
	}
	copy(addr[:], raw)
	lower := strings.ToLower(hexPart)
	upper := strings.ToUpper(hexPart)
	if hexPart == lower || hexPart == upper {
		return addr, false, nil
	}
	// EIP-55: letter case is decided by the keccak256
	// of the lowercase hex text.
	hash := keccak256([]byte(lower))
	for i := 0; i < 40; i++ {
		c := hexPart[i]
		if c >= '0' && c <= '9' {
			continue
		}
		nibble := hash[i/2] >> 4
		if i%2 == 1 {
			nibble = hash[i/2] & 0x0f
		}
		wantUpper := nibble >= 8
		isUpper := c >= 'A' && c <= 'F'
		if wantUpper != isUpper {
			return addr, false, fmt.Errorf("%s %q has a bad EIP-55 checksum (one mistyped character changes the address; re-copy it checksummed)", what, s)
		}
	}
	return addr, true, nil
}

func isZeroAddress(addr [20]byte) bool {
	return addr == [20]byte{}
}

// checksumAddress renders the EIP-55 form for display.
func checksumAddress(addr [20]byte) string {
	lower := hex.EncodeToString(addr[:])
	hash := keccak256([]byte(lower))
	out := []byte(lower)
	for i := 0; i < 40; i++ {
		nibble := hash[i/2] >> 4
		if i%2 == 1 {
			nibble = hash[i/2] & 0x0f
		}
		if nibble >= 8 && out[i] >= 'a' && out[i] <= 'f' {
			out[i] -= 'a' - 'A'
		}
	}
	return "0x" + string(out)
}

// parseValueWei accepts a canonical decimal string
// below 2^256. Floats, hex, signs, spaces and leading
// zeros are refused: value is the field where a
// parsing guess costs money.
func parseValueWei(s string) (*big.Int, error) {
	if s == "" || len(s) > 78 {
		return nil, fmt.Errorf("value_wei %q is not a canonical decimal string", s)
	}
	for _, c := range s {
		if c < '0' || c > '9' {
			return nil, fmt.Errorf("value_wei %q must be a plain decimal string of wei (no sign, fraction, exponent or hex)", s)
		}
	}
	if len(s) > 1 && s[0] == '0' {
		return nil, fmt.Errorf("value_wei %q has a leading zero", s)
	}
	v, ok := new(big.Int).SetString(s, 10)
	if !ok {
		return nil, fmt.Errorf("value_wei %q is not a decimal integer", s)
	}
	if v.BitLen() > 256 {
		return nil, fmt.Errorf("value_wei %q overflows uint256", s)
	}
	return v, nil
}

// etherString renders wei as an exact ether decimal
// (1 ether = 10^18 wei), trailing zeros trimmed. No
// float ever touches the value.
func etherString(wei *big.Int) string {
	s := wei.String()
	if len(s) <= 18 {
		s = strings.Repeat("0", 18-len(s)+1) + s
	}
	intPart, frac := s[:len(s)-18], s[len(s)-18:]
	frac = strings.TrimRight(frac, "0")
	if frac == "" {
		return intPart
	}
	return intPart + "." + frac
}

// parseHexBytes parses 0x-prefixed even-length hex,
// bounded. Empty ("0x") is allowed where the caller
// allows it.
func parseHexBytes(s string, what string, cap int) ([]byte, error) {
	if !strings.HasPrefix(s, "0x") {
		return nil, fmt.Errorf("%s must be 0x-prefixed hex", what)
	}
	hexPart := s[2:]
	if len(hexPart)%2 != 0 {
		return nil, fmt.Errorf("%s has odd-length hex", what)
	}
	if len(hexPart)/2 > cap {
		return nil, fmt.Errorf("%s is too large: %d bytes (limit %d bytes)", what, len(hexPart)/2, cap)
	}
	raw, err := hex.DecodeString(hexPart)
	if err != nil {
		return nil, fmt.Errorf("%s is not valid hex", what)
	}
	return raw, nil
}

// ---- ABI subset.

type abiKind int

const (
	abiAddress abiKind = iota
	abiBool
	abiUint
	abiInt
	abiBytesN
	abiBytes
	abiString
	abiArray
)

type abiType struct {
	kind     abiKind
	bits     int      // uint/int width, or bytesN length
	elem     *abiType // array element (static kinds only)
	fixedLen int      // array: -1 dynamic, >=0 fixed
	raw      string   // canonical type text as written
}

func (t *abiType) dynamic() bool {
	switch t.kind {
	case abiBytes, abiString:
		return true
	case abiArray:
		return t.fixedLen < 0
	}
	return false
}

// staticSize is the head size of a static type.
func (t *abiType) staticSize() int {
	if t.kind == abiArray {
		return t.fixedLen * 32
	}
	return 32
}

// parseSignature parses name(type,...) with no spaces
// and canonical type names only. The selector is
// keccak256 of exactly this text, so a non-canonical
// alias (uint for uint256) would silently name a
// different function; it is refused with the fix.
func parseSignature(sig string) (string, []*abiType, error) {
	if len(sig) == 0 || len(sig) > contractSigCap {
		return "", nil, fmt.Errorf("function signature is empty or over %d characters", contractSigCap)
	}
	if strings.ContainsAny(sig, " \t\r\n") {
		return "", nil, fmt.Errorf("function signature %q must not contain spaces (the selector hashes the exact text)", sig)
	}
	open := strings.IndexByte(sig, '(')
	if open <= 0 || !strings.HasSuffix(sig, ")") {
		return "", nil, fmt.Errorf("function signature %q must look like name(type,...)", sig)
	}
	name := sig[:open]
	for i, c := range name {
		ok := c == '_' || c == '$' || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (i > 0 && c >= '0' && c <= '9')
		if !ok {
			return "", nil, fmt.Errorf("function name %q is not a valid identifier", name)
		}
	}
	params := sig[open+1 : len(sig)-1]
	if strings.ContainsAny(params, "()") {
		return "", nil, fmt.Errorf("function signature %q uses tuples, which this verifier does not support (refusing to guess the encoding)", sig)
	}
	if params == "" {
		return name, nil, nil
	}
	parts := strings.Split(params, ",")
	if len(parts) > contractArgsCap {
		return "", nil, fmt.Errorf("function has %d parameters (limit %d)", len(parts), contractArgsCap)
	}
	types := make([]*abiType, 0, len(parts))
	for _, p := range parts {
		t, err := parseABIType(p)
		if err != nil {
			return "", nil, err
		}
		types = append(types, t)
	}
	return name, types, nil
}

func parseABIType(s string) (*abiType, error) {
	raw := s
	fixedLen := -2 // not an array
	if strings.HasSuffix(s, "]") {
		open := strings.LastIndexByte(s, '[')
		if open <= 0 {
			return nil, fmt.Errorf("unsupported ABI type %q", raw)
		}
		inner := s[open+1 : len(s)-1]
		base := s[:open]
		if strings.ContainsAny(base, "[]") {
			return nil, fmt.Errorf("unsupported ABI type %q: nested arrays are not supported (refusing to guess the encoding)", raw)
		}
		if inner == "" {
			fixedLen = -1
		} else {
			n, err := strconv.Atoi(inner)
			if err != nil || n < 1 || n > contractArrayCap || strconv.Itoa(n) != inner {
				return nil, fmt.Errorf("unsupported ABI type %q: fixed array length must be 1..%d", raw, contractArrayCap)
			}
			fixedLen = n
		}
		elem, err := parseABIBase(base, raw)
		if err != nil {
			return nil, err
		}
		if elem.dynamic() {
			return nil, fmt.Errorf("unsupported ABI type %q: arrays of dynamic types are not supported (refusing to guess the encoding)", raw)
		}
		return &abiType{kind: abiArray, elem: elem, fixedLen: fixedLen, raw: raw}, nil
	}
	t, err := parseABIBase(s, raw)
	if err != nil {
		return nil, err
	}
	return t, nil
}

func parseABIBase(s string, raw string) (*abiType, error) {
	switch s {
	case "address":
		return &abiType{kind: abiAddress, raw: raw}, nil
	case "bool":
		return &abiType{kind: abiBool, raw: raw}, nil
	case "string":
		return &abiType{kind: abiString, raw: raw}, nil
	case "bytes":
		return &abiType{kind: abiBytes, raw: raw}, nil
	case "uint", "int", "byte":
		canon := map[string]string{"uint": "uint256", "int": "int256", "byte": "bytes1"}[s]
		return nil, fmt.Errorf("ABI type %q is not canonical; write %q (the selector hashes the exact signature text)", s, canon)
	}
	for _, prefix := range []string{"uint", "int", "bytes"} {
		if !strings.HasPrefix(s, prefix) {
			continue
		}
		num := s[len(prefix):]
		n, err := strconv.Atoi(num)
		if err != nil || strconv.Itoa(n) != num {
			break
		}
		switch prefix {
		case "uint":
			if n >= 8 && n <= 256 && n%8 == 0 {
				return &abiType{kind: abiUint, bits: n, raw: raw}, nil
			}
		case "int":
			if n >= 8 && n <= 256 && n%8 == 0 {
				return &abiType{kind: abiInt, bits: n, raw: raw}, nil
			}
		case "bytes":
			if n >= 1 && n <= 32 {
				return &abiType{kind: abiBytesN, bits: n, raw: raw}, nil
			}
		}
		return nil, fmt.Errorf("unsupported ABI type %q", raw)
	}
	return nil, fmt.Errorf("unsupported ABI type %q (supported: address, bool, uintN, intN, bytesN, bytes, string, arrays of static types)", raw)
}

// argValue is a normalized argument: [20]byte, bool,
// *big.Int, []byte, string, or []any of those.
func convertArg(v any, t *abiType, what string) (any, error) {
	switch t.kind {
	case abiAddress:
		s, ok := v.(string)
		if !ok {
			return nil, fmt.Errorf("%s must be an address string", what)
		}
		addr, _, err := parseAddress(s, what)
		if err != nil {
			return nil, err
		}
		return addr, nil
	case abiBool:
		b, ok := v.(bool)
		if !ok {
			return nil, fmt.Errorf("%s must be a JSON boolean", what)
		}
		return b, nil
	case abiUint, abiInt:
		s, ok := v.(string)
		if !ok {
			return nil, fmt.Errorf("%s must be a decimal string (JSON numbers lose precision; refusing to guess)", what)
		}
		return parseArgInt(s, t, what)
	case abiBytesN:
		s, ok := v.(string)
		if !ok {
			return nil, fmt.Errorf("%s must be a 0x hex string", what)
		}
		raw, err := parseHexBytes(s, what, 32)
		if err != nil {
			return nil, err
		}
		if len(raw) != t.bits {
			return nil, fmt.Errorf("%s must be exactly %d bytes, got %d", what, t.bits, len(raw))
		}
		return raw, nil
	case abiBytes:
		s, ok := v.(string)
		if !ok {
			return nil, fmt.Errorf("%s must be a 0x hex string", what)
		}
		return parseHexBytes(s, what, contractBytesCap)
	case abiString:
		s, ok := v.(string)
		if !ok {
			return nil, fmt.Errorf("%s must be a JSON string", what)
		}
		if len(s) > contractStringCap {
			return nil, fmt.Errorf("%s is too large: %d bytes (limit %d bytes)", what, len(s), contractStringCap)
		}
		if !utf8.ValidString(s) {
			return nil, fmt.Errorf("%s is not valid UTF-8", what)
		}
		return s, nil
	case abiArray:
		arr, ok := v.([]any)
		if !ok {
			return nil, fmt.Errorf("%s must be a JSON array", what)
		}
		if len(arr) > contractArrayCap {
			return nil, fmt.Errorf("%s has %d elements (limit %d)", what, len(arr), contractArrayCap)
		}
		if t.fixedLen >= 0 && len(arr) != t.fixedLen {
			return nil, fmt.Errorf("%s must have exactly %d elements, got %d", what, t.fixedLen, len(arr))
		}
		out := make([]any, len(arr))
		for i, e := range arr {
			cv, err := convertArg(e, t.elem, fmt.Sprintf("%s[%d]", what, i))
			if err != nil {
				return nil, err
			}
			out[i] = cv
		}
		return out, nil
	}
	return nil, fmt.Errorf("%s has an unsupported type", what)
}

func parseArgInt(s string, t *abiType, what string) (*big.Int, error) {
	neg := strings.HasPrefix(s, "-")
	digits := strings.TrimPrefix(s, "-")
	if digits == "" || len(digits) > 78 {
		return nil, fmt.Errorf("%s %q is not a canonical decimal string", what, s)
	}
	for _, c := range digits {
		if c < '0' || c > '9' {
			return nil, fmt.Errorf("%s %q must be a plain decimal string", what, s)
		}
	}
	if len(digits) > 1 && digits[0] == '0' {
		return nil, fmt.Errorf("%s %q has a leading zero", what, s)
	}
	if neg && digits == "0" {
		return nil, fmt.Errorf("%s %q is negative zero; write \"0\"", what, s)
	}
	v, ok := new(big.Int).SetString(s, 10)
	if !ok {
		return nil, fmt.Errorf("%s %q is not a decimal integer", what, s)
	}
	if t.kind == abiUint {
		if v.Sign() < 0 || v.BitLen() > t.bits {
			return nil, fmt.Errorf("%s %q does not fit %s", what, s, t.raw)
		}
	} else {
		limit := new(big.Int).Lsh(big.NewInt(1), uint(t.bits-1))
		if v.Cmp(limit) >= 0 || v.Cmp(new(big.Int).Neg(limit)) < 0 {
			return nil, fmt.Errorf("%s %q does not fit %s", what, s, t.raw)
		}
	}
	return v, nil
}

// encodeWord renders one static value as its 32-byte
// word (fixed arrays render element words in order).
func encodeStatic(v any, t *abiType, out *bytes.Buffer) {
	switch t.kind {
	case abiAddress:
		addr := v.([20]byte)
		out.Write(make([]byte, 12))
		out.Write(addr[:])
	case abiBool:
		word := make([]byte, 32)
		if v.(bool) {
			word[31] = 1
		}
		out.Write(word)
	case abiUint:
		word := make([]byte, 32)
		v.(*big.Int).FillBytes(word)
		out.Write(word)
	case abiInt:
		n := v.(*big.Int)
		if n.Sign() < 0 {
			n = new(big.Int).Add(n, new(big.Int).Lsh(big.NewInt(1), 256))
		}
		word := make([]byte, 32)
		n.FillBytes(word)
		out.Write(word)
	case abiBytesN:
		raw := v.([]byte)
		out.Write(raw)
		out.Write(make([]byte, 32-len(raw)))
	case abiArray: // fixed, static elements
		for _, e := range v.([]any) {
			encodeStatic(e, t.elem, out)
		}
	}
}

func encodeDynamicTail(v any, t *abiType, out *bytes.Buffer) {
	writeLen := func(n int) {
		word := make([]byte, 32)
		big.NewInt(int64(n)).FillBytes(word)
		out.Write(word)
	}
	switch t.kind {
	case abiBytes:
		raw := v.([]byte)
		writeLen(len(raw))
		out.Write(raw)
		out.Write(make([]byte, (32-len(raw)%32)%32))
	case abiString:
		s := v.(string)
		writeLen(len(s))
		out.WriteString(s)
		out.Write(make([]byte, (32-len(s)%32)%32))
	case abiArray:
		arr := v.([]any)
		writeLen(len(arr))
		for _, e := range arr {
			encodeStatic(e, t.elem, out)
		}
	}
}

// encodeABI is the canonical head/tail encoding.
func encodeABI(values []any, types []*abiType) []byte {
	headSize := 0
	for _, t := range types {
		if t.dynamic() {
			headSize += 32
		} else {
			headSize += t.staticSize()
		}
	}
	var head, tail bytes.Buffer
	for i, t := range types {
		if t.dynamic() {
			word := make([]byte, 32)
			big.NewInt(int64(headSize + tail.Len())).FillBytes(word)
			head.Write(word)
			encodeDynamicTail(values[i], t, &tail)
		} else {
			encodeStatic(values[i], t, &head)
		}
	}
	return append(head.Bytes(), tail.Bytes()...)
}

// decodeStaticWord validates one 32-byte word as type
// t, padding included: non-zero padding is a
// different call than the one being previewed.
func decodeStaticWord(word []byte, t *abiType, what string) (any, error) {
	switch t.kind {
	case abiAddress:
		for _, b := range word[:12] {
			if b != 0 {
				return nil, fmt.Errorf("%s has non-zero address padding in calldata", what)
			}
		}
		var addr [20]byte
		copy(addr[:], word[12:])
		return addr, nil
	case abiBool:
		for _, b := range word[:31] {
			if b != 0 {
				return nil, fmt.Errorf("%s is not a canonical bool word in calldata", what)
			}
		}
		if word[31] > 1 {
			return nil, fmt.Errorf("%s is not a canonical bool word in calldata", what)
		}
		return word[31] == 1, nil
	case abiUint:
		v := new(big.Int).SetBytes(word)
		if v.BitLen() > t.bits {
			return nil, fmt.Errorf("%s overflows %s in calldata", what, t.raw)
		}
		return v, nil
	case abiInt:
		v := new(big.Int).SetBytes(word)
		if word[0]&0x80 != 0 {
			v.Sub(v, new(big.Int).Lsh(big.NewInt(1), 256))
		}
		limit := new(big.Int).Lsh(big.NewInt(1), uint(t.bits-1))
		if v.Cmp(limit) >= 0 || v.Cmp(new(big.Int).Neg(limit)) < 0 {
			return nil, fmt.Errorf("%s is not sign-extended %s in calldata", what, t.raw)
		}
		return v, nil
	case abiBytesN:
		for _, b := range word[t.bits:] {
			if b != 0 {
				return nil, fmt.Errorf("%s has non-zero padding in calldata", what)
			}
		}
		return append([]byte(nil), word[:t.bits]...), nil
	}
	return nil, fmt.Errorf("%s has an unsupported type", what)
}

// decodeABI decodes canonical ABI data (calldata
// after the selector). Offsets must be exactly where
// the encoder puts them, tails contiguous, lengths
// bounded, padding zero, and the data consumed
// exactly — anything else is a mismatch, not a
// best-effort decode.
func decodeABI(data []byte, types []*abiType) ([]any, error) {
	headSize := 0
	for _, t := range types {
		if t.dynamic() {
			headSize += 32
		} else {
			headSize += t.staticSize()
		}
	}
	if len(data) < headSize {
		return nil, fmt.Errorf("calldata arguments are truncated: %d bytes, head alone needs %d", len(data), headSize)
	}
	values := make([]any, len(types))
	cursor := headSize
	pos := 0
	for i, t := range types {
		what := fmt.Sprintf("arg %d (%s)", i, t.raw)
		if !t.dynamic() {
			if t.kind == abiArray {
				arr := make([]any, t.fixedLen)
				for j := range arr {
					v, err := decodeStaticWord(data[pos:pos+32], t.elem, fmt.Sprintf("%s[%d]", what, j))
					if err != nil {
						return nil, err
					}
					arr[j] = v
					pos += 32
				}
				values[i] = arr
			} else {
				v, err := decodeStaticWord(data[pos:pos+32], t, what)
				if err != nil {
					return nil, err
				}
				values[i] = v
				pos += 32
			}
			continue
		}
		offset := new(big.Int).SetBytes(data[pos : pos+32])
		pos += 32
		if !offset.IsInt64() || offset.Int64() != int64(cursor) {
			return nil, fmt.Errorf("%s has non-canonical offset %s in calldata (want %d)", what, offset.String(), cursor)
		}
		if cursor+32 > len(data) {
			return nil, fmt.Errorf("%s length word is truncated in calldata", what)
		}
		length := new(big.Int).SetBytes(data[cursor : cursor+32])
		cursor += 32
		switch t.kind {
		case abiBytes, abiString:
			cap := contractBytesCap
			if t.kind == abiString {
				cap = contractStringCap
			}
			if !length.IsInt64() || length.Int64() > int64(cap) {
				return nil, fmt.Errorf("%s length %s exceeds the %d-byte limit in calldata", what, length.String(), cap)
			}
			n := int(length.Int64())
			padded := (n + 31) / 32 * 32
			if cursor+padded > len(data) {
				return nil, fmt.Errorf("%s data is truncated in calldata", what)
			}
			raw := data[cursor : cursor+n]
			for _, b := range data[cursor+n : cursor+padded] {
				if b != 0 {
					return nil, fmt.Errorf("%s has non-zero padding in calldata", what)
				}
			}
			cursor += padded
			if t.kind == abiString {
				if !utf8.Valid(raw) {
					return nil, fmt.Errorf("%s is not valid UTF-8 in calldata", what)
				}
				values[i] = string(raw)
			} else {
				values[i] = append([]byte(nil), raw...)
			}
		case abiArray:
			if !length.IsInt64() || length.Int64() > contractArrayCap {
				return nil, fmt.Errorf("%s length %s exceeds the %d-element limit in calldata", what, length.String(), contractArrayCap)
			}
			n := int(length.Int64())
			if cursor+n*32 > len(data) {
				return nil, fmt.Errorf("%s elements are truncated in calldata", what)
			}
			arr := make([]any, n)
			for j := range arr {
				v, err := decodeStaticWord(data[cursor:cursor+32], t.elem, fmt.Sprintf("%s[%d]", what, j))
				if err != nil {
					return nil, err
				}
				arr[j] = v
				cursor += 32
			}
			values[i] = arr
		}
	}
	if cursor != len(data) {
		return nil, fmt.Errorf("calldata has %d trailing bytes after the arguments", len(data)-cursor)
	}
	return values, nil
}

// renderArg is the deterministic one-line summary of
// one argument; long strings/bytes are truncated with
// their length stated (the hash still covers them).
func renderArg(v any, t *abiType) string {
	switch t.kind {
	case abiAddress:
		return checksumAddress(v.([20]byte))
	case abiBool:
		if v.(bool) {
			return "true"
		}
		return "false"
	case abiUint, abiInt:
		return v.(*big.Int).String()
	case abiBytesN, abiBytes:
		raw := v.([]byte)
		s := "0x" + hex.EncodeToString(raw)
		if len(s) > 66 {
			return s[:66] + fmt.Sprintf("... (%d bytes)", len(raw))
		}
		return s
	case abiString:
		s := v.(string)
		if len(s) > 64 {
			return fmt.Sprintf("%q... (%d bytes)", s[:64], len(s))
		}
		return fmt.Sprintf("%q", s)
	case abiArray:
		parts := make([]string, 0, len(v.([]any)))
		for _, e := range v.([]any) {
			parts = append(parts, renderArg(e, t.elem))
		}
		s := "[" + strings.Join(parts, ", ") + "]"
		if len(s) > 96 {
			return s[:96] + fmt.Sprintf("... (%d elements)", len(parts))
		}
		return s
	}
	return "?"
}

// ---- The preview itself.

type contractPreview struct {
	chainID    uint64
	to         [20]byte
	toChecked  bool
	value      *big.Int
	function   string
	types      []*abiType
	values     []any
	hasValues  bool
	calldata   []byte
	gasLimit   *uint64
	codehash   string // rendered codehash line, "" if none
	warnings   []string
	calldataID [32]byte
}

// verifyContractPreview validates the input file's
// contents and builds the preview. Every failure is
// a verification failure with the reason named.
func verifyContractPreview(raw []byte) (*contractPreview, error) {
	if err := scanContractJSON(raw); err != nil {
		return nil, err
	}
	var in contractInput
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	dec.DisallowUnknownFields()
	if err := dec.Decode(&in); err != nil {
		return nil, fmt.Errorf("invalid preview: %v", err)
	}
	var extra any
	if err := dec.Decode(&extra); err != io.EOF {
		return nil, fmt.Errorf("trailing data after the JSON object")
	}
	p := &contractPreview{}
	if in.ChainID == nil {
		return nil, fmt.Errorf("chain_id is required")
	}
	chainID, err := parseChainID(in.ChainID)
	if err != nil {
		return nil, err
	}
	p.chainID = chainID
	if in.To == nil {
		return nil, fmt.Errorf("to is required")
	}
	to, checked, err := parseAddress(*in.To, "to")
	if err != nil {
		return nil, err
	}
	if isZeroAddress(to) {
		return nil, fmt.Errorf("to is the zero address; refusing to preview a call aimed at 0x0000000000000000000000000000000000000000")
	}
	p.to, p.toChecked = to, checked
	if !checked && strings.ToLower(*in.To) != "0x"+strings.Repeat("0", 40) {
		// All-digit addresses carry no case to check.
		hasLetter := strings.ContainsAny((*in.To)[2:], "abcdefABCDEF")
		if hasLetter {
			p.warnings = append(p.warnings, "to address is not EIP-55 checksummed; a mistyped character would not be caught")
		}
	}
	if in.ValueWei == nil {
		return nil, fmt.Errorf("value_wei is required (write \"0\" for a non-payable call)")
	}
	value, err := parseValueWei(*in.ValueWei)
	if err != nil {
		return nil, err
	}
	p.value = value
	if value.Sign() > 0 {
		p.warnings = append(p.warnings, "value is non-zero: this call would move "+etherString(value)+" ether (native coin) if sent")
	}
	if in.Args != nil && in.Function == nil {
		return nil, fmt.Errorf("args given without function; name the function or drop args")
	}
	var suppliedCalldata []byte
	if in.Calldata != nil {
		suppliedCalldata, err = parseHexBytes(*in.Calldata, "calldata", contractCalldataCap)
		if err != nil {
			return nil, err
		}
		if len(suppliedCalldata) > 0 && len(suppliedCalldata) < 4 {
			return nil, fmt.Errorf("calldata is %d bytes; a call carries a 4-byte selector or no calldata at all", len(suppliedCalldata))
		}
	}
	if in.Function != nil {
		_, types, err := parseSignature(*in.Function)
		if err != nil {
			return nil, err
		}
		p.function, p.types = *in.Function, types
		sigHash := keccak256([]byte(*in.Function))
		selector := sigHash[:4]
		if in.Args != nil {
			if len(in.Args) != len(types) {
				return nil, fmt.Errorf("function takes %d arguments, args has %d", len(types), len(in.Args))
			}
			values := make([]any, len(types))
			for i, t := range types {
				v, err := convertArg(in.Args[i], t, fmt.Sprintf("arg %d (%s)", i, t.raw))
				if err != nil {
					return nil, err
				}
				values[i] = v
			}
			p.values, p.hasValues = values, true
			built := append(append([]byte(nil), selector...), encodeABI(values, types)...)
			if suppliedCalldata != nil && !bytes.Equal(built, suppliedCalldata) {
				return nil, fmt.Errorf("calldata does not match function+args: selector/arguments encode to 0x%s..., supplied calldata starts 0x%s... (refusing to preview a call that is not the one described)",
					hex.EncodeToString(built[:min(8, len(built))]), hex.EncodeToString(suppliedCalldata[:min(8, len(suppliedCalldata))]))
			}
			p.calldata = built
		} else if suppliedCalldata != nil {
			if !bytes.Equal(suppliedCalldata[:4], selector) {
				return nil, fmt.Errorf("calldata selector 0x%s does not match function %s (selector 0x%s)",
					hex.EncodeToString(suppliedCalldata[:4]), *in.Function, hex.EncodeToString(selector))
			}
			values, err := decodeABI(suppliedCalldata[4:], types)
			if err != nil {
				return nil, err
			}
			// Belt: the decoded values must re-encode to
			// the exact supplied bytes.
			if rebuilt := append(append([]byte(nil), selector...), encodeABI(values, types)...); !bytes.Equal(rebuilt, suppliedCalldata) {
				return nil, fmt.Errorf("calldata is not the canonical encoding of its arguments")
			}
			p.values, p.hasValues = values, true
			p.calldata = suppliedCalldata
		} else {
			if len(types) > 0 {
				return nil, fmt.Errorf("function takes %d arguments; supply args or calldata", len(types))
			}
			p.values, p.hasValues = nil, true
			p.calldata = append([]byte(nil), selector...)
		}
	} else if suppliedCalldata != nil {
		p.calldata = suppliedCalldata
		if len(suppliedCalldata) == 0 {
			p.warnings = append(p.warnings, "no calldata and no function: this is a plain value transfer (or a receive/fallback call)")
		} else {
			p.warnings = append(p.warnings, "function not named: selector 0x"+hex.EncodeToString(suppliedCalldata[:4])+" is unverified against any signature")
		}
	} else {
		p.calldata = nil
		p.warnings = append(p.warnings, "no calldata and no function: this is a plain value transfer (or a receive/fallback call)")
	}
	// Zero-address argument warning (a burn/renounce
	// shape worth seeing, not a refusal).
	for i, t := range p.types {
		if t.kind == abiAddress && p.hasValues && isZeroAddress(p.values[i].([20]byte)) {
			p.warnings = append(p.warnings, fmt.Sprintf("arg %d is the zero address", i))
		}
	}
	if in.GasLimit != nil {
		gas, err := parseChainID(in.GasLimit) // same canonical-integer shape
		if err != nil {
			return nil, fmt.Errorf("gas_limit must be a plain integer above 0")
		}
		if gas > contractGasCap {
			return nil, fmt.Errorf("gas_limit %d exceeds the sanity limit %d", gas, contractGasCap)
		}
		intrinsic := uint64(21000)
		for _, b := range p.calldata {
			if b == 0 {
				intrinsic += 4
			} else {
				intrinsic += 16
			}
		}
		if gas < intrinsic {
			return nil, fmt.Errorf("gas_limit %d is below the intrinsic minimum %d for this calldata; the call could not even start", gas, intrinsic)
		}
		if gas == intrinsic && len(p.calldata) > 0 {
			p.warnings = append(p.warnings, "gas_limit equals the intrinsic minimum; contract execution needs more than that")
		}
		p.gasLimit = &gas
	} else {
		p.warnings = append(p.warnings, "gas_limit not specified; the wallet would estimate it")
	}
	// Codehash: compared locally only when the code is
	// supplied. An expected hash alone cannot be
	// checked offline, and the preview says so.
	var deployed []byte
	if in.DeployedCode != nil {
		deployed, err = parseHexBytes(*in.DeployedCode, "deployed_code", contractCodeCap)
		if err != nil {
			return nil, err
		}
	}
	if in.ExpectedCodehash != nil {
		want, err := parseHexBytes(*in.ExpectedCodehash, "expected_codehash", 32)
		if err != nil {
			return nil, err
		}
		if len(want) != 32 {
			return nil, fmt.Errorf("expected_codehash must be 32 bytes, got %d", len(want))
		}
		if deployed != nil {
			got := keccak256(deployed)
			if !bytes.Equal(got[:], want) {
				return nil, fmt.Errorf("deployed_code hashes to 0x%s, not the expected_codehash 0x%s; the code at the target is not the code that was reviewed",
					hex.EncodeToString(got[:]), hex.EncodeToString(want))
			}
			p.codehash = "0x" + hex.EncodeToString(want) + " (matches supplied deployed_code)"
		} else {
			p.codehash = "0x" + hex.EncodeToString(want) + " (expected; NOT checked — no deployed_code supplied and no RPC offline)"
			p.warnings = append(p.warnings, "expected_codehash cannot be verified offline without deployed_code")
		}
	} else if deployed != nil {
		got := keccak256(deployed)
		p.codehash = "0x" + hex.EncodeToString(got[:]) + " (of supplied deployed_code; nothing pinned to compare)"
	}
	if deployed != nil && len(deployed) == 0 {
		p.warnings = append(p.warnings, "supplied deployed_code is empty: the target holds no contract code (an EOA, or the wrong address)")
	}
	p.calldataID = keccak256(p.calldata)
	return p, nil
}

// renderContractPreview is the deterministic plain
// preview. It prints in full on every path that gets
// this far, acknowledged or refused.
func renderContractPreview(p *contractPreview) string {
	var b strings.Builder
	b.WriteString("contract preview (offline, read-only)\n")
	if name := chainName(p.chainID); name != "" {
		fmt.Fprintf(&b, "chain_id: %d (%s)\n", p.chainID, name)
	} else {
		fmt.Fprintf(&b, "chain_id: %d (name not verified offline)\n", p.chainID)
	}
	checked := "not checksummed"
	if p.toChecked {
		checked = "EIP-55 checksummed"
	}
	fmt.Fprintf(&b, "to: %s (%s)\n", checksumAddress(p.to), checked)
	fmt.Fprintf(&b, "value_wei: %s\n", p.value.String())
	fmt.Fprintf(&b, "value_ether: %s\n", etherString(p.value))
	if p.function != "" {
		fmt.Fprintf(&b, "function: %s\n", p.function)
		fmt.Fprintf(&b, "selector: 0x%s\n", hex.EncodeToString(p.calldata[:4]))
		if len(p.types) > 0 {
			b.WriteString("args:\n")
			for i, t := range p.types {
				fmt.Fprintf(&b, "  [%d] %s %s\n", i, t.raw, renderArg(p.values[i], t))
			}
		} else {
			b.WriteString("args: (none)\n")
		}
	} else if len(p.calldata) >= 4 {
		fmt.Fprintf(&b, "function: (not named)\nselector: 0x%s (unverified)\n", hex.EncodeToString(p.calldata[:4]))
	} else {
		b.WriteString("function: (none)\nselector: (none)\n")
	}
	fmt.Fprintf(&b, "calldata: %d bytes\n", len(p.calldata))
	fmt.Fprintf(&b, "calldata_hash: 0x%s\n", hex.EncodeToString(p.calldataID[:]))
	if p.gasLimit != nil {
		fmt.Fprintf(&b, "gas_limit: %d\n", *p.gasLimit)
	} else {
		b.WriteString("gas_limit: (not specified)\n")
	}
	if p.codehash != "" {
		fmt.Fprintf(&b, "codehash: %s\n", p.codehash)
	}
	if len(p.warnings) == 0 {
		b.WriteString("warnings: (none)\n")
	} else {
		b.WriteString("warnings:\n")
		for _, w := range p.warnings {
			b.WriteString("  - " + w + "\n")
		}
	}
	return b.String()
}

// cmdVerifyContract is the CLI surface. stdin/stdout/
// stderr and the terminal fact are parameters so the
// yes-gate is testable without a pty; the real call
// passes the process streams.
func cmdVerifyContract(args []string) int {
	return runVerifyContract(args, os.Stdin, os.Stdout, os.Stderr,
		isTTY(os.Stdin) && isTTY(os.Stdout))
}

func runVerifyContract(args []string, stdin io.Reader, stdout, stderr io.Writer, terminal bool) int {
	args = parseStyleFlags(args)
	yes := false
	var files []string
	for _, a := range args {
		switch {
		case a == "--yes":
			yes = true
		case strings.HasPrefix(a, "-"):
			fmt.Fprint(stderr, "usage: grass verify-contract [--yes] <preview.json>\n")
			return 2
		default:
			files = append(files, a)
		}
	}
	if len(files) != 1 {
		fmt.Fprint(stderr, "usage: grass verify-contract [--yes] <preview.json>\n")
		return 2
	}
	raw, err := readBoundedRegular(files[0], contractFileCap)
	if err != nil {
		fmt.Fprintf(stderr, "grass: %v\n", err)
		return 1
	}
	preview, err := verifyContractPreview(raw)
	if err != nil {
		fmt.Fprintf(stderr, "grass: verification failed: %v\n", err)
		return 1
	}
	fmt.Fprint(stdout, renderContractPreview(preview))
	if !yes {
		if !terminal {
			fmt.Fprint(stderr, "grass: refusing to confirm the preview: not a terminal and --yes not given; re-run interactively or pass --yes to acknowledge (preview only either way — this tool never signs or sends)\n")
			return 1
		}
		token := hex.EncodeToString(preview.calldataID[:])[58:]
		fmt.Fprint(stderr, "Type the last 6 hex characters of calldata_hash to acknowledge this preview: ")
		line, err := bufio.NewReader(io.LimitReader(stdin, 256)).ReadString('\n')
		if err != nil && line == "" {
			fmt.Fprint(stderr, "\ngrass: acknowledgement refused (no input); nothing was signed or sent\n")
			return 1
		}
		if !strings.EqualFold(strings.TrimSpace(line), token) {
			fmt.Fprint(stderr, "grass: acknowledgement refused (confirmation did not match the calldata hash); nothing was signed or sent\n")
			return 1
		}
	}
	fmt.Fprint(stdout, "PREVIEW ONLY — not signed, not sent\n")
	fmt.Fprint(stdout, "No wallet, signing, RPC or network was used.\n")
	return 0
}
