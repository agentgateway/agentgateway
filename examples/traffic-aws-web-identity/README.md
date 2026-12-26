## AWS Web Identity Example

This example signs AWS requests with credentials from STS `AssumeRoleWithWebIdentity`. Each caller sends their own OIDC token, the gateway exchanges it for a session of its own, and AWS sees each caller as a separate session of one role. The gateway needs no AWS credentials.

The token must come from an OIDC provider registered in IAM, with an audience the provider lists (`sts.amazonaws.com` below). STS validates the token. The gateway only checks that it has not expired, and caches each token's credentials until shortly before they expire.

### AWS setup

Register your IdP as an [IAM OIDC identity provider](https://docs.aws.amazon.com/IAM/latest/UserGuide/id_roles_providers_create_oidc.html), then create a role it can assume. This trust policy admits any token from `idp.example.com` issued for `sts.amazonaws.com`:

```json
{
  "Version": "2012-10-17",
  "Statement": [{
    "Effect": "Allow",
    "Principal": {"Federated": "arn:aws:iam::123456789012:oidc-provider/idp.example.com"},
    "Action": "sts:AssumeRoleWithWebIdentity",
    "Condition": {"StringEquals": {"idp.example.com:aud": "sts.amazonaws.com"}}
  }]
}
```

The role's permissions can use the token's subject, for example to give each caller their own S3 prefix:

```json
{
  "Effect": "Allow",
  "Action": ["s3:GetObject", "s3:PutObject"],
  "Resource": "arn:aws:s3:::my-bucket/users/${idp.example.com:sub}/*"
}
```

### Running the example

Set `roleArn` in `config.yaml` to your role, then start agentgateway:

```bash
cargo run -- -f examples/traffic-aws-web-identity/config.yaml
```

Send a token from your IdP as a bearer token. STS returns the session it maps to:

```bash
TOKEN=...   # an ID token from your IdP
curl -s localhost:3000/ -H "authorization: Bearer $TOKEN" \
  -d 'Action=GetCallerIdentity&Version=2011-06-15'
```

The `Arn` is `arn:aws:sts::123456789012:assumed-role/web-identity-users/<sub>`. Without `sessionName`, the session is named after the token's `sub`, with characters AWS does not allow replaced by `.`. The S3 route names it after the `email` claim instead.

S3 checks the payload hash, so send `x-amz-content-sha256` with the body's SHA-256:

```bash
SUB=...   # the token's sub claim
curl -s -X PUT "localhost:3001/my-bucket/users/$SUB/hello.txt" -H "authorization: Bearer $TOKEN" \
  -H "x-amz-content-sha256: $(printf hello | shasum -a 256 | cut -d' ' -f1)" --data-binary hello
```

A request without a token gets a 400, and an expired token gets a 401. A token STS rejects gets a 400.

To read the token from another header, set `token.request.source`, for example `{header: {name: x-id-token}}`. A JWT authentication policy on the same route removes the token before it reaches `backendAuth` unless it sets `preserveToken`.
