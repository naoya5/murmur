# Transcribe a local file to stdout

Use the `murmur` executable inside the signed macOS bundle. The app does not need
to be open. Naming one file is consent to process that file, not to open a
microphone or share the meeting library. No CLI/MCP library grant is required;
existing meeting and MCP commands retain their own access checks.

```sh
cli=/Applications/Murmur.app/Contents/MacOS/murmur
"$cli" transcribe ./speech.wav
"$cli" transcribe ./interview.m4a --language en > interview.txt
"$cli" transcribe --model haas-ja-v1.0-q5_k -- ./-clip.wav
```

Use one fully downloaded local PCM WAV or AAC-LC/ALAC M4A. Directories, symlinks
(including parent components), parent traversal, placeholders, streams/stdin and
URLs are not supported. Use the actual local path, not a symlink such as
`/tmp`. The existing importer limits apply: up to 1 GiB of input and one hour
of mono 16 kHz decoded audio (at most 115,200,000 bytes of sample storage).
The compiled CLI and its matching signed decoder must be in the same intact
bundle. Neither PATH nor a configurable helper is used.

Default: Japanese, the catalog's standard Japanese recognition model. English
uses the standard English model. `--model` accepts an installed catalog
recognition ID supporting the chosen language. All require installed Silero VAD;
install these explicitly from Murmur's Models screen. This path uses the Meetings
GGUF recognizer, not the separate Haas v1.5 Core ML dictation engine or a rewrite
model. It does not load your personal dictionary or read/edit app settings.

Successful output contains recognized text, one bounded recognition window per
line, not speaker identities, timestamps or a meeting. Text is printed only
after all decoding and recognition succeeds. Redirection is your shell's
action; the shell can create or truncate the destination even if recognition
fails. Neither selected audio nor intermediate PCM is written to disk by the
CLI. OS swap/crash handling and shell history are outside that guarantee.

| Exit | Meaning |
| --- | --- |
| 0 | Complete transcript on stdout, or help |
| 1 | File/decoder/recognizer/timeout/output error |
| 2 | Usage, unsupported extension or unsupported model choice |
| 3 | Required installed models unavailable |
| 4 | No speech recognized |
| 130 / 143 | Interrupted / terminated |

Ctrl-C cancels the owned decoder/recognition job. Decoder waiting is bounded
and no other process is signalled by name. Native/VFS scheduling cannot be
hard-bounded. Interruption or an output I/O failure during delivery can leave a partial write after recognition.

## Opt-in real-model validation

The default suite drives the actual CLI with synthetic input and an isolated
HOME for argument failures, missing models and privacy. Signed codec tests
exercise PCM WAV, AAC, ALAC and a mismatched helper under both parent identities.
For positive ASR, explicitly point to a freshly packaged CLI and dedicated
fixture weights (catalog default Japanese + Silero); no model is downloaded.
The test copies/verifies the weights into a temporary home and compares the
synthetic WAV and AAC transcripts:

```sh
MURMUR_TEST_CLI="$test_bundle/Contents/MacOS/murmur" MURMUR_TEST_MODELS="$fixture_models" \
  cargo test -p murmur-cli --test transcribe signed_cli_recognizes -- --ignored
```
