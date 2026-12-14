# Throwaway test keys

These RSA keys were made for the tests alone, with `openssl genrsa
-traditional -out throwaway-rsa-2048.pem 2048` and `openssl pkcs8 -topk8
-nocrypt`. They protect nothing: no GitHub App, host or service knows them.
`throwaway-rsa-2048-public.der` is the public half of the same key (PKCS#1
`RSAPublicKey`, made with `openssl rsa -RSAPublicKey_out -outform DER`), used to
check signatures.

They are read only by tests under `crates/hub/tests`, never by `src`. GitHub may
raise a secret-scanning notice for them; it is safe to dismiss.
