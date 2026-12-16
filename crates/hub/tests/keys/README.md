# Throwaway test keys

These RSA keys were made for the tests alone, with `openssl genrsa
-traditional -out throwaway-rsa-2048.pem 2048` and `openssl pkcs8 -topk8
-nocrypt`. They protect nothing: no GitHub App, host or service knows them.
`throwaway-rsa-2048-public.der` is the public half of the same key (PKCS#1
`RSAPublicKey`, made with `openssl rsa -RSAPublicKey_out -outform DER`), used to
check signatures.

They are read only by tests under `crates/hub/tests`, never by `src`. GitHub may
raise a secret-scanning notice for them; it is safe to dismiss.

`throwaway-p256-pkcs8.der` is a P-256 key (made with `openssl ecparam -name
prime256v1 -genkey -noout | openssl pkcs8 -topk8 -nocrypt -outform DER`). The
sign-in tests use it as the key of a made-up authenticator. It protects
nothing: no passkey of the owner is, or was, this key.

`throwaway-ed25519-openssh` is an OpenSSH ed25519 private key (made with
`ssh-keygen -t ed25519 -N '' -C throwaway-test-key`). It is a throwaway for the
signing tests: the tag objects in `fixtures/signing/` were made with it by real
git. Never register it anywhere, on GitHub or elsewhere.
