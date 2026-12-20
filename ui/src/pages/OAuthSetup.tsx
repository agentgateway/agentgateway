import type { ClientOAuthDefaults } from '@/api/runtimeApi';
import { apiScopes, clientCallbacks, validClientUrl } from '@/clientSetup';
import { ClientCode } from '@/components/ClientCode';
import { CopyButton } from '@/components/CopyButton';
import { StatusBanner } from '@/components/Primitives';

export function clientOAuth(defaults: ClientOAuthDefaults | undefined, codex: boolean) {
	const clientId = defaults?.clientId?.trim();
	if (!clientId) return;
	const issuer = defaults?.issuer?.trim() ?? '';
	const authorizationUrl = defaults?.authorizationUrl?.trim() ?? '';
	const tokenUrl = defaults?.tokenUrl?.trim() ?? '';
	const scopes = defaults?.scopes?.join(' ').trim() || 'openid offline_access';
	if (codex ? validClientUrl(authorizationUrl) && validClientUrl(tokenUrl) : validClientUrl(issuer))
		return { clientId, issuer, authorizationUrl, tokenUrl, scopes };
}

export function NativeOAuthSetup({
	codex,
	baseUrl,
	model,
	auth
}: {
	codex: boolean;
	baseUrl: string;
	model: string;
	auth: NonNullable<ReturnType<typeof clientOAuth>>;
}) {
	const { clientId, issuer, authorizationUrl, tokenUrl, scopes } = auth;
	if (codex) {
		const code = `model = ${JSON.stringify(model)}
model_provider = "agentgateway"

[model_providers.agentgateway]
name = "Agentgateway"
base_url = ${JSON.stringify(`${baseUrl}/v1`)}
wire_api = "responses"
requires_openai_auth = false

[model_providers.agentgateway.gateway_oauth]
authorization_url = ${JSON.stringify(authorizationUrl)}
token_url = ${JSON.stringify(tokenUrl)}
client_id = ${JSON.stringify(clientId)}
redirect_port = ${clientCallbacks.codexAndOpenCode.port}
scopes = ${JSON.stringify(scopes.split(' '))}`;
		return (
			<>
				<ol className="client-recipe-steps">
					<li>
						Save the file as <code>~/.codex/agentgateway.config.toml</code>.
					</li>
					<li>
						In your project folder, run <code>codex --profile agentgateway</code>{' '}
						<CopyButton layout="icon" value="codex --profile agentgateway" /> and sign in through
						your browser.
					</li>
				</ol>
				<ClientCode code={code} language="toml" filename="agentgateway.config.toml" />
			</>
		);
	}
	if (/^http:/i.test(baseUrl))
		return (
			<StatusBanner state="warn" title="Claude Code requires HTTPS">
				Claude Code only signs in to gateways whose URL starts with https://. Use an API key, or
				serve the gateway over HTTPS.
			</StatusBanner>
		);
	// Claude Code sends the ID token by default, whose audience is the client ID. An API scope (Entra)
	// asks for an access token for that API instead.
	const apiScope = apiScopes(scopes.split(' ')).length > 0;
	const code = JSON.stringify(
		{
			env: { ANTHROPIC_BASE_URL: baseUrl, ANTHROPIC_MODEL: model || undefined },
			inferenceIdpOidc: {
				issuer,
				clientId,
				redirectPort: clientCallbacks.claudeCode.port,
				...(apiScope && { bearerTokenType: 'access_token' }),
				...(scopes !== 'openid offline_access' && { scopes })
			}
		},
		null,
		2
	);
	const paths = [
		['macOS', '/Library/Application Support/ClaudeCode/managed-settings.json'],
		['Linux and WSL', '/etc/claude-code/managed-settings.json'],
		['Windows', 'C:\\Program Files\\ClaudeCode\\managed-settings.json']
	];
	return (
		<>
			<ol className="client-recipe-steps">
				<li>
					Download <code>managed-settings.json</code> below and save it to Claude Code&apos;s
					managed settings location. This usually needs administrator rights. If the file already
					exists, merge these settings into it.
					<dl className="client-callbacks">
						{paths.map(([os, path]) => (
							<div key={os}>
								<dt>{os}</dt>
								<dd>
									<code>{path}</code>
									<CopyButton layout="icon" value={path} />
								</dd>
							</div>
						))}
					</dl>
				</li>
				<li>
					Run <code>claude</code>. Your browser opens to sign in. If it doesn&apos;t, type{' '}
					<code>/login</code>.
				</li>
				<li>
					To confirm, type <code>/status</code>. The <strong>Gateway sign-in</strong> line shows
					your account.
				</li>
			</ol>
			<ClientCode code={code} language="json" filename="managed-settings.json" />
			<small className="muted">
				To set this up for many machines, deploy the same settings through your device management
				(MDM).{' '}
				<a
					href="https://code.claude.com/docs/en/llm-gateway-rollout#set-up-sign-in-with-company-accounts"
					target="_blank"
					rel="noreferrer"
				>
					Setup guide
				</a>
			</small>
		</>
	);
}
