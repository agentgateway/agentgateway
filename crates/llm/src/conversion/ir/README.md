# LLM intermediate representation

The gateway translates between client and provider formats through a shared
intermediate representation (IR). Each format implements the directions it
supports, so providers and clients can reuse the same converters.

## How conversions work

| Direction | Client format | IR | Provider format |
| --- | --- | --- | --- |
| Request → | `parse.rs` | `Request` | `render.rs` |
| Buffered reply ← | `write.rs` | `Reply` | `decode.rs` |
| Streamed reply ← | `write_stream.rs` | `Event` | `read_stream.rs` |

For buffered translations, readers implement `ReadIntoIr` and writers
implement `WriteFromIr`. Their conversion contexts carry any additional
settings or information the format needs.

The reader and writer share one `Drops` per translation. With debug logging
enabled, it records fields the reader left unread and fields the writer
could not represent.

## Streamed replies

A route pairs a provider's `ReadEvents` implementation with a client's
`WriteEvents` implementation and passes both to `stream::serve`.

The reader translates each provider event into zero or more IR events.
The writer consumes them before the next provider event is read, allowing
text and tool argument deltas to borrow from the provider's frame.

`stream::serve` handles framing, backpressure, error handling and
telemetry. On success, it calls the writer's `finish` once with the stop
reason and usage collected by the reader. After a provider error, the
reader can still collect usage without sending further output.

A reader whose provider splits text into parts, or finishes each tool call,
says so with `TextDone` and `ToolDone`, so a Messages client gets a block
for each part and each call's block closes when the call is done.

## Adding a provider

If the provider uses an existing wire format, reuse its implementations
and pass provider-specific settings through the conversion context.

For a new wire format, register a module in `ir/mod.rs` and implement the
directions it supports.

- `render.rs` implements `WriteFromIr<Request>` for the provider's request
  type.
- `decode.rs` implements `ReadIntoIr<Reply>` for its reply type, preserving
  the order of reply parts and mapping the stop reason and token usage.
- `read_stream.rs` implements `ReadEvents` for streamed replies, naming the
  `Frames` the provider sends them in, such as SSE or AWS EventStream.

Connect these implementations to the supported client formats in the
provider's conversion code.

Use `ReplyPlan` when decoding a reply requires information from request
rendering. For example, Bedrock uses it to restore the client's original
tool names.

## Testing

- Use golden tests for complete translations.
- Keep tests for a single reader or writer in its format module.
- Put cross-format buffered tests in `ir/tests.rs`.
- Test streamed translations through their route entry points in
  `ir/stream/tests/`.
- When a format's streamed and buffered replies should agree, compare its
  reader or writer on its own in `ir/stream/tests/agreement.rs`.
