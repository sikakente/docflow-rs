# 0009. Uploads that are safe to repeat

- Status: accepted
- Date: 2026-12-26

## Context

A client that gets no answer to `POST /documents`, or a 503, can't tell whether the document exists. Sending it again created a second document, with a second model call and a second review. Not sending it again risked losing it. Request timeouts make this more common.

## Decision

A client can send an `Idempotency-Key` header, of 1 to 255 ASCII characters. Sending the same file again with the same key returns the same document.

- **The key reserves a document id.** Before anything is stored, a row in `upload_keys` ties the key to a new id and to the file's SHA-256. A repeat gets the id that is already there.
- **A repeat runs the same steps again, not a replay of a saved response.** Every step is already safe to repeat for one id: the file is stored under its hash, `Uploaded` can only be appended at position 1, and Restate knows a start by the document id. So a repeat finishes whatever the first attempt didn't, including one that was stored but never started.
- **It doesn't start a document the worker has touched.** Trying again after processing failed is a separate decision, not a side effect of a network retry.
- **The same key with a different file is a 422.** Only the bytes are compared. A changed filename is ignored, and the first one stays.
- **Two at once both succeed**, with the same id. Nobody is asked to wait.
- **Only the SHA-256 of the key is stored.** Clients put order numbers and names in these.

Without the header, every upload is a new document, as before. The header is optional because uploading the same page twice on purpose is legitimate.

## Alternatives

- **Derive the document id from the key.** It needs no table. But ids would stop being ordered by time, and anyone who guesses a key such as `invoice-123` could work out the id, which is all that protects a document until there is authentication.
- **Put the key in the `Uploaded` event, with a unique index on it.** One source of truth, but it changes an event for the sake of a transport concern, and the event couldn't be found until it was written.
- **Save the whole response.** The usual design for payments. A saved 503 is no help to a client whose document needs finishing.
- **Treat identical bytes as the same upload.** Two people can photograph, or send, the same receipt for different reasons.

## Consequences

- `deduplicated` is `true` in the answer to a repeat, because the bytes were already stored.
- Keys are kept until someone deletes them. Rows are small, and deleting one only makes its key usable again. There is no clean-up job yet.
- A key can point at a document that was never recorded, if the first attempt stopped early and nobody tried again. Nothing reads it.
- Keys are shared by all clients. Once there is authentication, they should be per client.
