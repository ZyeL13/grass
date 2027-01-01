// VS Code extension gates (v3.23.0): the declarative
// extension under editors/vscode/ must stay in sync
// with the lexer and with the release version, the
// same discipline the vim/nano highlighting already
// has (TestEditorHighlightingCoversLexerKeywords).
// These tests read files only; no editor is launched
// and no VS Code integration is claimed as tested
// beyond JSON validity, keyword equality, manifest
// paths, and version sync.

package main

import (
	"encoding/json"
	"os"
	"path/filepath"
	"regexp"
	"strings"
	"testing"
)

const vscodeDir = "../../editors/vscode"

func readVSCodeJSON(t *testing.T, rel string) (map[string]any, []byte) {
	t.Helper()
	data, err := os.ReadFile(filepath.Join(vscodeDir, rel))
	if err != nil {
		t.Fatalf("read editors/vscode/%s: %v", rel, err)
	}
	// Duplicate keys are refused, not last-wins
	// (v3.25.1): a second "main" must not hide behind
	// the first one the gate read.
	if err := checkDuplicateJSONKeys(data); err != nil {
		t.Fatalf("editors/vscode/%s: %v", rel, err)
	}
	var doc map[string]any
	if err := json.Unmarshal(data, &doc); err != nil {
		t.Fatalf("editors/vscode/%s is not valid JSON: %v", rel, err)
	}
	return doc, data
}

// TestVSCodeGrammarCoversLexerKeywords — the TextMate
// grammar's keyword groups must equal the lexer
// keyword set exactly, both ways: a missing keyword
// highlights as a plain identifier, a stale one
// colours a word the language no longer has.
func TestVSCodeGrammarCoversLexerKeywords(t *testing.T) {
	lexer, err := os.ReadFile("../../compiler/src/lexer.rs")
	if err != nil {
		t.Fatalf("read lexer: %v", err)
	}
	re := regexp.MustCompile(`"([a-zA-Z0-9_]+)" => TokenKind::`)
	matches := re.FindAllStringSubmatch(string(lexer), -1)
	if len(matches) < 70 {
		t.Fatalf("only %d lexer keywords found; regex stale?", len(matches))
	}
	lexerWords := map[string]bool{}
	for _, m := range matches {
		lexerWords[m[1]] = true
	}
	grammar, raw := readVSCodeJSON(t, "syntaxes/grass.tmLanguage.json")
	if grammar["scopeName"] != "source.grass" {
		t.Fatalf("grammar scopeName = %v, want source.grass", grammar["scopeName"])
	}
	// In the JSON file the patterns are escaped, so a
	// keyword group reads \\b(word|word)\\b in raw bytes.
	group := regexp.MustCompile(`\\\\b\(([a-zA-Z0-9_|]+)\)\\\\b`)
	grammarWords := map[string]bool{}
	for _, m := range group.FindAllStringSubmatch(string(raw), -1) {
		for _, w := range strings.Split(m[1], "|") {
			grammarWords[w] = true
		}
	}
	if len(grammarWords) == 0 {
		t.Fatalf("no grammar keywords parsed; parser stale?")
	}
	for w := range lexerWords {
		if !grammarWords[w] {
			t.Errorf("grammar missing lexer keyword %q", w)
		}
	}
	for w := range grammarWords {
		if !lexerWords[w] {
			t.Errorf("grammar has stale keyword %q (not in lexer.rs)", w)
		}
	}
	// The non-keyword scopes the grammar promises:
	// comments, strings, numbers, function defs/calls,
	// operators, punctuation. A rename that drops one
	// fails here instead of silently uncolouring it.
	for _, scope := range []string{
		"comment.line.number-sign.grass",
		"string.quoted.double.grass",
		"constant.numeric.integer.grass",
		"constant.numeric.float.grass",
		"entity.name.function.grass",
		"entity.name.function.call.grass",
		"keyword.operator.assignment.grass",
		"punctuation.section.block.grass",
		"punctuation.section.array.grass",
	} {
		if !strings.Contains(string(raw), scope) {
			t.Errorf("grammar missing scope %q", scope)
		}
	}
}

// TestVSCodeExtensionManifest — package.json must
// declare exactly the allowlisted surface (v3.28.0:
// main + activation + trust capabilities + commands +
// configuration for the LSP client, still no
// dependencies), its version must equal the CLI
// version, every contributed path must exist, the
// language configuration must state # comments and
// the three bracket pairs, and snippets must be
// well-formed with unique prefixes.
func TestVSCodeExtensionManifest(t *testing.T) {
	pkg, _ := readVSCodeJSON(t, "package.json")
	// Allowlist, not denylist (v3.25.1 LOW): "main" is
	// only one entrypoint — "browser", "scripts",
	// "extensionDependencies", "extensionPack",
	// "capabilities" and any future field must fail the
	// gate until a human adds it here deliberately.
	allowedTop := map[string]bool{
		"activationEvents": true, "capabilities": true,
		"categories": true, "contributes": true,
		"description": true, "displayName": true,
		"engines": true, "keywords": true, "license": true,
		"main": true, "name": true, "publisher": true,
		"repository": true, "version": true,
	}
	for field := range pkg {
		if !allowedTop[field] {
			t.Errorf("package.json has unlisted field %q; allowlist it deliberately or remove it", field)
		}
	}
	if pkg["version"] != version {
		t.Errorf("package.json version = %v, want CLI version %s", pkg["version"], version)
	}
	if pkg["name"] != "grass" || pkg["publisher"] == nil || pkg["publisher"] == "" {
		t.Errorf("package.json name/publisher = %v/%v, want grass/<publisher>", pkg["name"], pkg["publisher"])
	}
	contributes, ok := pkg["contributes"].(map[string]any)
	if !ok {
		t.Fatalf("package.json contributes missing or not an object")
	}
	// Same allowlist discipline inside contributes:
	// menus/views/debuggers/themes/task definitions
	// are behaviour beyond the LSP client surface.
	for field := range contributes {
		switch field {
		case "languages", "grammars", "snippets",
			"commands", "configuration":
		default:
			t.Errorf("contributes has unlisted field %q; allowlist it deliberately or remove it", field)
		}
	}
	// Every contributed path must exist on disk, so a
	// renamed file cannot ship a broken extension.
	var paths []string
	languages, _ := contributes["languages"].([]any)
	if len(languages) != 1 {
		t.Fatalf("contributes.languages has %d entries, want 1", len(languages))
	}
	lang, _ := languages[0].(map[string]any)
	if lang["id"] != "grass" {
		t.Errorf("language id = %v, want grass", lang["id"])
	}
	exts, _ := lang["extensions"].([]any)
	if len(exts) != 1 || exts[0] != ".grass" {
		t.Errorf("language extensions = %v, want [.grass]", exts)
	}
	if p, _ := lang["configuration"].(string); p != "" {
		paths = append(paths, p)
	} else {
		t.Errorf("language configuration path missing")
	}
	grammars, _ := contributes["grammars"].([]any)
	if len(grammars) != 1 {
		t.Fatalf("contributes.grammars has %d entries, want 1", len(grammars))
	}
	gram, _ := grammars[0].(map[string]any)
	if gram["language"] != "grass" || gram["scopeName"] != "source.grass" {
		t.Errorf("grammar contribution = %v/%v, want grass/source.grass", gram["language"], gram["scopeName"])
	}
	if p, _ := gram["path"].(string); p != "" {
		paths = append(paths, p)
	} else {
		t.Errorf("grammar path missing")
	}
	snippets, _ := contributes["snippets"].([]any)
	if len(snippets) != 1 {
		t.Fatalf("contributes.snippets has %d entries, want 1", len(snippets))
	}
	snip, _ := snippets[0].(map[string]any)
	if snip["language"] != "grass" {
		t.Errorf("snippets language = %v, want grass", snip["language"])
	}
	if p, _ := snip["path"].(string); p != "" {
		paths = append(paths, p)
	} else {
		t.Errorf("snippets path missing")
	}
	for _, p := range paths {
		if _, err := os.Stat(filepath.Join(vscodeDir, p)); err != nil {
			t.Errorf("contributed path %s does not exist: %v", p, err)
		}
	}

	// Language configuration: # line comments (Grass
	// has no block comments), the three bracket pairs,
	// auto-closing for brackets and quotes.
	conf, _ := readVSCodeJSON(t, "language-configuration.json")
	comments, _ := conf["comments"].(map[string]any)
	if comments["lineComment"] != "#" {
		t.Errorf("lineComment = %v, want #", comments["lineComment"])
	}
	if _, ok := comments["blockComment"]; ok {
		t.Errorf("blockComment declared; Grass has no block comments")
	}
	brackets, _ := conf["brackets"].([]any)
	wantBrackets := map[string]bool{"{}": false, "[]": false, "()": false}
	for _, b := range brackets {
		pair, _ := b.([]any)
		if len(pair) == 2 {
			open, _ := pair[0].(string)
			close, _ := pair[1].(string)
			if _, ok := wantBrackets[open+close]; ok {
				wantBrackets[open+close] = true
			}
		}
	}
	for pair, found := range wantBrackets {
		if !found {
			t.Errorf("brackets missing pair %s", pair)
		}
	}
	auto, _ := conf["autoClosingPairs"].([]any)
	if len(auto) < 4 {
		t.Errorf("autoClosingPairs has %d entries, want brackets + quote", len(auto))
	}
	if _, ok := conf["indentationRules"]; !ok {
		t.Errorf("indentationRules missing")
	}

	// Snippets: valid JSON (checked by the reader),
	// every entry has a prefix and a non-empty body,
	// prefixes are unique so none shadows another.
	snipDoc, _ := readVSCodeJSON(t, "snippets/grass.json")
	if len(snipDoc) == 0 {
		t.Fatalf("snippets file is empty")
	}
	seen := map[string]string{}
	for name, rawEntry := range snipDoc {
		entry, _ := rawEntry.(map[string]any)
		prefix, _ := entry["prefix"].(string)
		if prefix == "" {
			t.Errorf("snippet %q has no prefix", name)
			continue
		}
		if other, dup := seen[prefix]; dup {
			t.Errorf("snippet prefix %q used by both %q and %q", prefix, other, name)
		}
		seen[prefix] = name
		body, _ := entry["body"].([]any)
		if len(body) == 0 {
			t.Errorf("snippet %q has an empty body", name)
		}
	}
}

// TestVSCodeLspClientWiring (v3.28.0) — the extension
// ships a dependency-free LSP client: main points at
// extension.js, activation is onLanguage:grass, the
// server command settings are restricted in
// untrusted workspaces, and extension.js contains
// the trust guard, the no-shell spawn, and every
// method grass lsp advertises. Static gate only: no
// editor is launched, so live VS Code behaviour is
// not claimed here (the framing helpers are exercised
// under node when available in development).
func TestVSCodeLspClientWiring(t *testing.T) {
	pkg, _ := readVSCodeJSON(t, "package.json")
	if pkg["main"] != "./extension.js" {
		t.Errorf("main = %v, want ./extension.js", pkg["main"])
	}
	if _, ok := pkg["dependencies"]; ok {
		t.Errorf("dependencies declared; the LSP client is dependency-free")
	}
	events, _ := pkg["activationEvents"].([]any)
	if len(events) != 1 || events[0] != "onLanguage:grass" {
		t.Errorf("activationEvents = %v, want [onLanguage:grass]", events)
	}
	caps, _ := pkg["capabilities"].(map[string]any)
	untrusted, _ := caps["untrustedWorkspaces"].(map[string]any)
	if untrusted["supported"] != "limited" {
		t.Errorf("untrustedWorkspaces.supported = %v, want limited", untrusted["supported"])
	}
	restricted, _ := untrusted["restrictedConfigurations"].([]any)
	restrictedSet := map[string]bool{}
	for _, r := range restricted {
		if s, ok := r.(string); ok {
			restrictedSet[s] = true
		}
	}
	for _, want := range []string{"grass.lsp.command", "grass.lsp.args"} {
		if !restrictedSet[want] {
			t.Errorf("restrictedConfigurations missing %q", want)
		}
	}
	contributes, _ := pkg["contributes"].(map[string]any)
	commands, _ := contributes["commands"].([]any)
	foundRestart := false
	for _, c := range commands {
		if cmd, _ := c.(map[string]any); cmd["command"] == "grass.restartLsp" {
			foundRestart = true
		}
	}
	if !foundRestart {
		t.Errorf("contributes.commands missing grass.restartLsp")
	}
	conf, _ := contributes["configuration"].(map[string]any)
	props, _ := conf["properties"].(map[string]any)
	for _, want := range []string{
		"grass.lsp.enabled", "grass.lsp.command", "grass.lsp.args",
	} {
		if _, ok := props[want]; !ok {
			t.Errorf("configuration properties missing %q", want)
		}
	}
	src, err := os.ReadFile(filepath.Join(vscodeDir, "extension.js"))
	if err != nil {
		t.Fatalf("read extension.js: %v", err)
	}
	for _, want := range []string{
		"vscode.workspace.isTrusted",
		"shell: false",
		`"initialize"`,
		`"initialized"`,
		`"shutdown"`,
		"textDocument/didOpen",
		"textDocument/didChange",
		"textDocument/didClose",
		"textDocument/publishDiagnostics",
		"textDocument/hover",
		"textDocument/completion",
		"grass.restartLsp",
		"registerHoverProvider",
		"registerCompletionItemProvider",
		"createDiagnosticCollection",
		"child.stdin.on(\"error\"",
	} {
		if !strings.Contains(string(src), want) {
			t.Errorf("extension.js missing %q", want)
		}
	}
	if strings.Contains(string(src), "shell: true") {
		t.Errorf("extension.js spawns through a shell")
	}
}
