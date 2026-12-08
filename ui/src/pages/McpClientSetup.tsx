import { Input } from 'antd';
import { Server } from 'lucide-react';
import { Fragment, useState } from 'react';

import {
	Dropdown,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	StatusBanner
} from '@/components/Primitives';
import { maskKey } from '@/credentialDisplay';
import { mcpGatewayUrl } from '@/gatewayUrls';
import { useMcpEndpoints, useRuntimeInfo } from '@/hooks';
import { mcpEndpointLabel } from '@/mcp';
import { type ClientRecipe, ClientRecipeCard } from '@/pages/ClientSetup';

export function McpClientSetupPage() {
	const { endpoints, targetsHidden } = useMcpEndpoints();
	const runtime = useRuntimeInfo();
	const [endpointPath, setEndpointPath] = useState('');
	const selectedEndpoint =
		endpoints.find(endpoint => (endpoint.endpoint ?? '') === endpointPath) ?? endpoints[0];
	const derivedUrl = mcpGatewayUrl(runtime.data?.config?.endpoints.mcp, selectedEndpoint?.path);
	const [serverUrl, setServerUrl] = useState(derivedUrl);
	const [serverUrlTouched, setServerUrlTouched] = useState(false);
	const [serverName, setServerName] = useState('agentgateway');
	const [bearerToken, setBearerToken] = useState('');
	const [selectedIntegration, setSelectedIntegration] = useState('claude-code');

	const effectiveUrl = serverUrlTouched ? serverUrl : derivedUrl;
	const effectiveName = serverName.trim() || 'agentgateway';
	const hasTargets = endpoints.some(endpoint => endpoint.targets.length > 0);
	const recipes = mcpClientRecipes({
		url: effectiveUrl.trim(),
		serverName: effectiveName,
		bearerToken: bearerToken.trim()
	});
	const activeRecipe = recipes.find(recipe => recipe.id === selectedIntegration) ?? recipes[0];

	return (
		<div className="page-stack">
			<PageHeader
				title="Client Setup"
				description="Generate connection settings and snippets for MCP clients."
			/>
			{!hasTargets ? (
				targetsHidden ? (
					<StatusBanner state="info" title="MCP servers are hidden">
						Your access does not include viewing MCP servers.
					</StatusBanner>
				) : (
					<StatusBanner state="warn" title="No MCP servers configured">
						Add an MCP server before connecting clients to the gateway.
					</StatusBanner>
				)
			) : null}

			<section className="client-setup-layout">
				<Panel className="client-setup-controls">
					<div className="section-heading">
						<h3>Connection</h3>
					</div>
					{endpoints.length > 1 ? (
						<FieldGroup label="MCP endpoint">
							<Dropdown
								ariaLabel="MCP endpoint"
								value={selectedEndpoint?.endpoint ?? ''}
								options={endpoints.map(endpoint => ({
									value: endpoint.endpoint ?? '',
									label: mcpEndpointLabel(endpoint),
									description: `${endpoint.targets.length} ${endpoint.targets.length === 1 ? 'server' : 'servers'}`,
									icon: <Server size={16} />
								}))}
								onChange={value => {
									setEndpointPath(value);
									setServerUrlTouched(false);
								}}
							/>
						</FieldGroup>
					) : null}
					<Field label="MCP endpoint URL" hint="Streamable HTTP endpoint clients connect to.">
						<Input
							value={effectiveUrl}
							onChange={event => {
								setServerUrlTouched(true);
								setServerUrl(event.target.value);
							}}
							placeholder={derivedUrl}
						/>
					</Field>
					<Field label="Server name" hint="Identifier used in client configuration files.">
						<Input
							value={serverName}
							onChange={event => setServerName(event.target.value)}
							placeholder="agentgateway"
						/>
					</Field>
					<Field
						label="Bearer token"
						hint="Optional Authorization header for endpoints with MCP authentication."
					>
						<Input
							value={bearerToken}
							onChange={event => setBearerToken(event.target.value)}
							placeholder="Optional bearer token"
						/>
					</Field>
					<div className="client-setup-summary">
						<div>
							<span>Endpoint URL</span>
							<code>{effectiveUrl.trim() || 'Not set'}</code>
						</div>
						<div>
							<span>Transport</span>
							<code>Streamable HTTP</code>
						</div>
						<div>
							<span>Auth</span>
							<code>{bearerToken.trim() ? `Bearer ${maskKey(bearerToken.trim())}` : 'None'}</code>
						</div>
					</div>
				</Panel>

				{effectiveUrl.trim() ? (
					<ClientRecipeCard
						recipe={activeRecipe}
						recipes={recipes}
						selectedIntegration={activeRecipe.id}
						onSelectIntegration={setSelectedIntegration}
					/>
				) : (
					<Panel>
						<StatusBanner state="info" title="Enter the MCP endpoint URL">
							Client snippets appear once the URL is set, so they never carry a placeholder host.
						</StatusBanner>
					</Panel>
				)}
			</section>
		</div>
	);
}

function mcpClientRecipes(args: {
	url: string;
	serverName: string;
	bearerToken: string;
}): ClientRecipe[] {
	const authHeader = args.bearerToken ? `Bearer ${args.bearerToken}` : '';
	const headersObj = authHeader ? { Authorization: authHeader } : undefined;
	const continuation = '\\';
	const claudeCodeHeader = authHeader
		? ` ${continuation}\n  --header ${JSON.stringify(`Authorization: ${authHeader}`)}`
		: '';
	const codexTomlAuth = args.bearerToken
		? `\n# export AGENTGATEWAY_MCP_TOKEN=${JSON.stringify(args.bearerToken)}\nbearer_token_env_var = "AGENTGATEWAY_MCP_TOKEN"`
		: '';
	const gooseYamlHeaders = authHeader
		? `\n    headers:\n      Authorization: ${JSON.stringify(authHeader)}`
		: '';
	const continueYamlHeaders = authHeader
		? `\n    requestOptions:\n      headers:\n        Authorization: ${JSON.stringify(authHeader)}`
		: '';
	const inspectorHeader = authHeader
		? ` ${continuation}\n  --header ${JSON.stringify(`Authorization: ${authHeader}`)}`
		: '';

	return [
		{
			id: 'claude-code',
			title: 'Claude Code',
			description: 'Register agentgateway as a remote HTTP MCP server in Claude Code.',
			icon: 'claude',
			language: 'bash',
			code: `claude mcp add --transport http ${JSON.stringify(args.serverName)} ${JSON.stringify(args.url)}${claudeCodeHeader}`
		},
		{
			id: 'claude-desktop',
			title: 'Claude Desktop',
			description: 'Connect Claude Desktop to agentgateway as a custom MCP connector.',
			icon: 'claude',
			steps: [
				<Fragment key="open-connectors">
					Open Claude Desktop and go to <strong>Settings</strong> &gt; <strong>Connectors</strong>.
				</Fragment>,
				<Fragment key="add-connector">
					Click <strong>Add custom connector</strong>, enter the name and remote MCP server URL,
					then save.
				</Fragment>
			],
			language: 'text',
			code: authHeader
				? `Name: ${args.serverName}\nRemote MCP server URL: ${args.url}\nAuthorization: ${authHeader}`
				: `Name: ${args.serverName}\nRemote MCP server URL: ${args.url}`
		},
		{
			id: 'codex',
			title: 'Codex CLI',
			description: 'Add agentgateway as a remote MCP server in Codex CLI.',
			icon: 'codex',
			steps: [
				<Fragment key="cli">
					Run <code>codex mcp add</code>, or add the TOML block below to{' '}
					<code>~/.codex/config.toml</code>.
				</Fragment>
			],
			language: 'bash',
			code: args.bearerToken
				? `export AGENTGATEWAY_MCP_TOKEN=${JSON.stringify(args.bearerToken)}
codex mcp add ${JSON.stringify(args.serverName)} --url ${JSON.stringify(args.url)} --bearer-token-env-var AGENTGATEWAY_MCP_TOKEN

# Or add to ~/.codex/config.toml:
# [mcp_servers.${tomlKey(args.serverName)}]
# url = ${JSON.stringify(args.url)}${codexTomlAuth.replaceAll('\n', '\n# ')}`
				: `codex mcp add ${JSON.stringify(args.serverName)} --url ${JSON.stringify(args.url)}

# Or add to ~/.codex/config.toml:
# [mcp_servers.${tomlKey(args.serverName)}]
# url = ${JSON.stringify(args.url)}`
		},
		{
			id: 'cursor',
			title: 'Cursor',
			description: 'Connect Cursor to agentgateway via .cursor/mcp.json.',
			icon: 'cursor',
			steps: [
				<Fragment key="add-config">
					Add this configuration to <code>.cursor/mcp.json</code> in your project (or{' '}
					<code>~/.cursor/mcp.json</code> globally).
				</Fragment>,
				<Fragment key="enable">
					Open <strong>Cursor Settings</strong> &gt; <strong>Tools &amp; MCP</strong> to verify the
					server is connected.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					mcpServers: {
						[args.serverName]: {
							url: args.url,
							...(headersObj ? { headers: headersObj } : {})
						}
					}
				},
				null,
				2
			)
		},
		{
			id: 'vscode',
			title: 'VS Code',
			description: 'Connect VS Code Copilot agent mode to agentgateway via .vscode/mcp.json.',
			icon: 'copilot',
			steps: [
				<Fragment key="add-config">
					Add this configuration to <code>.vscode/mcp.json</code> in your workspace.
				</Fragment>,
				<Fragment key="start">
					Open the file and click <strong>Start</strong> above the server entry, or reload the
					window.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					servers: {
						[args.serverName]: {
							type: 'http',
							url: args.url,
							...(headersObj ? { headers: headersObj } : {})
						}
					}
				},
				null,
				2
			)
		},
		{
			id: 'windsurf',
			title: 'Windsurf',
			description: 'Connect Windsurf to agentgateway via mcp_config.json.',
			icon: 'windsurf',
			steps: [
				<Fragment key="add-config">
					Add this configuration to <code>~/.codeium/windsurf/mcp_config.json</code>.
				</Fragment>,
				<Fragment key="refresh">
					Click <strong>Refresh</strong> in the Windsurf MCP panel to load tools.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					mcpServers: {
						[args.serverName]: {
							serverUrl: args.url,
							...(headersObj ? { headers: headersObj } : {})
						}
					}
				},
				null,
				2
			)
		},
		{
			id: 'opencode',
			title: 'OpenCode',
			description: 'Connect OpenCode to agentgateway as a remote MCP server.',
			icon: 'opencode',
			steps: [
				<Fragment key="add-config">
					Add this <code>mcp</code> block to <code>opencode.json</code> in your project root.
				</Fragment>,
				<Fragment key="run">
					Run <code>opencode</code> from the same directory.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					$schema: 'https://opencode.ai/config.json',
					mcp: {
						[args.serverName]: {
							type: 'remote',
							url: args.url,
							enabled: true,
							...(headersObj ? { headers: headersObj } : {})
						}
					}
				},
				null,
				2
			)
		},
		{
			id: 'goose',
			title: 'Goose',
			description: 'Connect Goose to agentgateway as a streamable HTTP extension.',
			icon: 'goose',
			steps: [
				<Fragment key="add-config">
					Add this extension to <code>~/.config/goose/config.yaml</code> under{' '}
					<code>extensions</code>.
				</Fragment>,
				<Fragment key="run">
					Start a new <code>goose session</code> to load the MCP tools.
				</Fragment>
			],
			language: 'text',
			code: `extensions:
  ${args.serverName}:
    name: ${args.serverName}
    type: streamable_http
    uri: ${JSON.stringify(args.url)}
    enabled: true${gooseYamlHeaders}`
		},
		{
			id: 'continue',
			title: 'Continue',
			description: 'Connect Continue to agentgateway via .continue/mcpServers.',
			icon: 'continue',
			steps: [
				<Fragment key="add-config">
					Save this file as <code>.continue/mcpServers/{args.serverName}.yaml</code> in your
					workspace.
				</Fragment>,
				<Fragment key="reload">Reload Continue to use the MCP tools in Agent mode.</Fragment>
			],
			language: 'text',
			code: `name: ${args.serverName}
version: 0.0.1
schema: v1
mcpServers:
  - name: ${args.serverName}
    type: streamable-http
    url: ${JSON.stringify(args.url)}${continueYamlHeaders}`
		},
		{
			id: 'mcp-inspector',
			title: 'MCP Inspector',
			description: 'Inspect tools, resources, and prompts on agentgateway with MCP Inspector.',
			icon: 'mcp',
			language: 'bash',
			code: `npx @modelcontextprotocol/inspector ${continuation}
  --transport http ${continuation}
  --server-url ${JSON.stringify(args.url)}${inspectorHeader}`
		}
	];
}

function tomlKey(name: string) {
	return /^[A-Za-z0-9_-]+$/.test(name) ? name : JSON.stringify(name);
}
