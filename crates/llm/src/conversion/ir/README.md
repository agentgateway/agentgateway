# LLM intermediate representation

The gateway translates buffered requests and replies through a shared
intermediate representation (IR). A new provider can support multiple
client formats without a separate converter for each one.

## How buffered conversions work

A wire format can serve clients, providers or both. Its module has one
file per direction it supports.

| Direction | Client format | Shared model | Provider format |
| --- | --- | --- | --- |
| Request → | `parse.rs` reads it | `Request` | `render.rs` writes it |
| Reply ← | `write.rs` writes it | `Reply` | `decode.rs` reads it |

Readers implement `ReadIntoIr` and writers implement `WriteFromIr`. Both share
one `Drops` per translation, which records the fields the reader left unread
and the fields the writer could not represent.

## Adding a provider

If the provider uses a wire format the gateway already supports, reuse that
format's `render.rs` and `decode.rs` and pass provider settings through the
conversion context.

Otherwise, register a new module in `ir/mod.rs` with:

- `render.rs`: `WriteFromIr<Request>` for the provider's request type, mapping
  the conversation, tools and generation settings.
- `decode.rs`: `ReadIntoIr<Reply>` for its reply type, keeping the order of
  reply parts and mapping the stop reason and token usage.

Then connect both implementations to the client formats in the provider's
conversion code. `ReplyPlan` carries information from request rendering
to reply decoding, such as the original tool names to restore for the client.

Use golden tests for whole translations, keep tests for one reader or writer
in its format module, and put cross-format tests in `ir/tests.rs`.
