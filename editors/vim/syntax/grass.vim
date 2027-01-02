" Grass syntax highlighting (CP7, v3.12.0).
" Keyword lists mirror compiler/src/lexer.rs; a Go test
" (TestEditorHighlightingCoversLexerKeywords) fails if a
" lexer keyword is missing here or in the nano file.
if exists("b:current_syntax")
  finish
endif

syntax keyword grassControl fn if else while for in break continue return import
syntax keyword grassDecl let mut
syntax keyword grassBool true false
syntax keyword grassBuiltin print len push has del assert exec clone
syntax keyword grassBuiltin json_parse json_stringify json_kind json_get json_at
syntax keyword grassBuiltin json_len json_has json_as_int json_as_float
syntax keyword grassBuiltin json_as_string json_as_bool json_is_null json_obj
syntax keyword grassBuiltin json_arr json_null json_from_string json_from_int
syntax keyword grassBuiltin json_from_float json_from_bool json_set json_push json_del
syntax keyword grassBuiltin http_get http_post_json http_get_h http_post_json_h
syntax keyword grassBuiltin args env read_file write_file sleep_ms concat
syntax keyword grassBuiltin contains starts_with trim to_int exit_code eprint
syntax keyword grassBuiltin now_ms to_string split join list_dir substring
syntax keyword grassBuiltin replace path_join file_exists mkdir remove_file
syntax keyword grassBuiltin append_file read_stdin format_ms is_error
syntax keyword grassBuiltin error_message with_context expect_ok to_float
syntax keyword grassBuiltin float_to_int float_to_string
syntax keyword grassBuiltin pow sqrt log exp floor ceil round abs min max sin cos tan atan2 PI E rng_seed rng_next rng_range rng_float

syntax match grassNumber "\v<\d+(\.\d+)?([eE][+-]?\d+)?>"
syntax region grassString start=+"+ skip=+\\.+ end=+"+ oneline
syntax match grassComment "#.*$"
syntax match grassOperator ":=\|=>\|==\|!=\|<=\|>=\|&&\|||"

highlight default link grassControl Keyword
highlight default link grassDecl StorageClass
highlight default link grassBool Boolean
highlight default link grassBuiltin Function
highlight default link grassNumber Number
highlight default link grassString String
highlight default link grassComment Comment
highlight default link grassOperator Operator

let b:current_syntax = "grass"
