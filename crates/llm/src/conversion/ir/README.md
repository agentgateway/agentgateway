# LLM intermediate representation

Buffered conversions go through a shared `Request` or `Reply`.
`ReadIntoIr` interprets the source format. `WriteFromIr` decides how to
represent the result in the destination format.

On the client side, a format reads requests and writes replies. On the
provider side, it writes requests and reads replies. A format can serve
either role or both, and several providers can share a wire format.

For example, a Messages request becomes a Responses request in two steps.

```rust,ignore
let mut dropped = ir::Drops::logged("messages request fields not sent to responses");
let request = req.into_ir(&mut dropped)?;
let request = types::responses::Request::from_ir(request, &mut dropped)?;
```

Both steps share `Drops` to track what the reader left unread and what the
writer could not represent. Each implementation chooses its own context
and error type, so a conversion can be infallible and still report losses.

`ReplyPlan` carries information needed on the way back, such as the original
tool names when Bedrock required them to be renamed.
