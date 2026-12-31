import { dump } from 'js-yaml';

import { apiScopes, callbackUrl, clientCallbacks } from '@/clientSetup';
import { ClientCode } from '@/components/ClientCode';
import { CopyButton } from '@/components/CopyButton';

const agentDesktop = (
	<a
		href="https://agentdesktop.dev/docs/getting-started/standalone/"
		target="_blank"
		rel="noreferrer"
	>
		AgentDesktop
	</a>
);

export function DesktopSetup(props: {
	client: string;
	baseUrl: string;
	model: string;
	issuer: string;
	clientId: string;
	scopes: string;
}) {
	const { client, baseUrl, model, issuer, clientId, scopes } = props;
	const claude = client === 'claude-desktop';
	const vscode = client === 'github-copilot';

	const programs = vscode
		? { vscode: { useLlmGateway: true, copilotChat: 'ownModels', models: { [model]: {} } } }
		: { pi: { useLlmGateway: true, model } };
	const code = claude
		? `Gateway base URL: ${baseUrl}
Credential kind: Interactive sign-in
Sign-in flow: Browser
Redirect port: ${clientCallbacks.claudeDesktop.port}
Issuer URL: ${issuer}
Client ID: ${clientId}
Bearer token: ${apiScopes(scopes.trim().split(/\s+/)).length ? 'Access token' : 'ID token'}
Scopes: ${scopes}
Models: ${model}`
		: dump(
				{
					daemon: { user: true, ...(vscode && { llmProxy: { listen: '127.0.0.1:4010' } }) },
					llmGateway: {
						url: baseUrl,
						authentication: {
							type: 'oidc',
							issuer,
							clientId,
							redirectUri: callbackUrl(clientCallbacks.agentDesktop),
							scopes: scopes.trim().split(/\s+/),
							...(/^http:/i.test(issuer) && { allowInsecure: true })
						}
					},
					programs
				},
				{ lineWidth: -1 }
			);
	return (
		<>
			{claude ? (
				<ol className="client-recipe-steps">
					<li>
						Enable developer mode in <strong>Help → Troubleshooting</strong> and restart Claude
						Desktop.
					</li>
					<li>
						Open <strong>Developer → Configure Third-Party Inference → Gateway</strong>. Enter these
						settings, save and restart.{' '}
						<a
							href="https://agentgateway.dev/docs/standalone/latest/integrations/llm/clients/claude-desktop/"
							target="_blank"
							rel="noreferrer"
						>
							Setup guide
						</a>
					</li>
				</ol>
			) : (
				<ol className="client-recipe-steps">
					<li>Install {agentDesktop} to sign in through your browser.</li>
					<li>
						Download <code>agentdesktop.yaml</code> below.
					</li>
					<li>
						In your download folder, run{' '}
						<code>agentdesktop daemon --user --config agentdesktop.yaml</code>{' '}
						<CopyButton
							layout="icon"
							value="agentdesktop daemon --user --config agentdesktop.yaml"
						/>
						. Sign in, leave the daemon running and restart your client.
					</li>
				</ol>
			)}
			<ClientCode
				code={code}
				language={claude ? 'text' : 'yaml'}
				filename={claude ? undefined : 'agentdesktop.yaml'}
			/>
		</>
	);
}
