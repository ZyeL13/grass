// Duplicate JSON keys (v3.25.1 LOW): Go's decoder silently
// keeps the last value of a duplicated object key, so a
// grass.lock, registry index, test cache or LSP message
// could say two things and be read as the second — while
// grassc's strict lock reader refuses the same file. Every
// JSON document the CLI trusts is scanned with this first:
// duplicate keys at any level are an error, never last-wins.
// (Grass programs' own json_parse keeps its documented
// last-wins language semantics; this is about files and
// protocol messages the tool itself acts on.)
package main

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
)

// checkDuplicateJSONKeys reports the first duplicated
// object key in one JSON value, or a syntax error. Depth is
// bounded so a pathological document cannot grow the stack
// without limit; legitimate lock/registry/cache/LSP shapes
// nest a handful of levels.
func checkDuplicateJSONKeys(raw []byte) error {
	dec := json.NewDecoder(bytes.NewReader(raw))
	dec.UseNumber()
	if err := scanJSONValue(dec, 0); err != nil {
		return err
	}
	if _, err := dec.Token(); err != io.EOF {
		return fmt.Errorf("trailing data after the JSON value")
	}
	return nil
}

const jsonScanMaxDepth = 512

func scanJSONValue(dec *json.Decoder, depth int) error {
	if depth > jsonScanMaxDepth {
		return fmt.Errorf("JSON nesting too deep (limit %d)", jsonScanMaxDepth)
	}
	tok, err := dec.Token()
	if err != nil {
		return fmt.Errorf("not valid JSON: %v", err)
	}
	delim, ok := tok.(json.Delim)
	if !ok {
		return nil // scalar
	}
	switch delim {
	case '{':
		seen := map[string]bool{}
		for dec.More() {
			keyTok, err := dec.Token()
			if err != nil {
				return fmt.Errorf("not valid JSON: %v", err)
			}
			key, ok := keyTok.(string)
			if !ok {
				return fmt.Errorf("not valid JSON: object key is not a string")
			}
			if seen[key] {
				return fmt.Errorf("duplicate key %q", key)
			}
			seen[key] = true
			if err := scanJSONValue(dec, depth+1); err != nil {
				return err
			}
		}
		if _, err := dec.Token(); err != nil {
			return fmt.Errorf("not valid JSON: %v", err)
		}
		return nil
	case '[':
		for dec.More() {
			if err := scanJSONValue(dec, depth+1); err != nil {
				return err
			}
		}
		if _, err := dec.Token(); err != nil {
			return fmt.Errorf("not valid JSON: %v", err)
		}
		return nil
	default:
		return fmt.Errorf("not valid JSON: unexpected %q", string(delim))
	}
}
