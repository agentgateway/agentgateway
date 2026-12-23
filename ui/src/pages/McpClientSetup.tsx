import { Link } from '@tanstack/react-router';
import { Input } from 'antd';
import { Server } from 'lucide-react';
import { Fragment, useState } from 'react';

import { httpWarning, shellQuote, usesRemoteHttp } from '@/clientSetup';
import { Dropdown, Field, FieldGroup, StatusBanner } from '@/components/Primitives';
import { mcpGatewayUrl } from '@/gatewayUrls';
import { useMcpClientAuth, useMcpEndpoints, useRuntimeInfo } from '@/hooks';
import { mcpEndpointLabel } from '@/mcp';
import { type ClientRecipe, ClientRecipeBody } from '@/pages/ClientSetup';

export function McpClientSection(props: { client: string }) {
	const { endpoints, targetsHidden } = useMcpEndpoints();
	const runtime = useRuntimeInfo();
	const [endpointPath, setEndpointPath] = useState('');
	const selectedEndpoint =
		endpoints.find(endpoint => (endpoint.endpoint ?? '') === endpointPath) ?? endpoints[0];
	const url = mcpGatewayUrl(runtime.data, selectedEndpoint?.path);
	const auth = useMcpClientAuth(selectedEndpoint);
	const [serverName, setServerName] = useState('agentgateway');
	const [apiKey, setApiKey] = useState('');
	// With mcpAuthentication, clients sign in on their own.
	const keyField = !auth.policiesKnown
		? 'optional'
		: auth.negotiatesAuth
			? auth.acceptsKeys && 'optional'
			: auth.acceptsKeys
				? 'key'
				: auth.requiresBearer && 'token';
	const bearerToken = keyField ? apiKey.trim() : '';

	const recipe = mcpClientRecipes({
		url,
		serverName: serverName.trim() || 'agentgateway',
		bearerToken
	}).find(recipe => recipe.id === props.client);
	if (!recipe) return null;
	const hasTargets = endpoints.some(endpoint => endpoint.targets.length > 0);

	return (
		<>
			{!hasTargets &&
				(targetsHidden ? (
					<StatusBanner state="info" title="MCP servers are hidden">
						Your access does not include viewing MCP servers.
					</StatusBanner>
				) : (
					<StatusBanner state="warn" title="No MCP servers configured">
						<Link to="/mcp/servers">Add an MCP server</Link> before connecting clients to the
						gateway.
					</StatusBanner>
				))}
			<div className="client-fields">
				{endpoints.length > 1 && (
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
							onChange={setEndpointPath}
						/>
					</FieldGroup>
				)}
				<Field label="Server name" hint="How the tools are named in the client.">
					<Input
						value={serverName}
						onChange={event => setServerName(event.target.value)}
						placeholder="agentgateway"
					/>
				</Field>
				{keyField && (
					<Field
						label={
							keyField === 'key'
								? 'API key'
								: keyField === 'token'
									? 'Bearer token'
									: 'API key or token'
						}
						hint={
							keyField === 'key'
								? 'The MCP endpoint requires an API key.'
								: keyField === 'token'
									? 'The MCP endpoint requires a token from your identity provider.'
									: 'Only if the MCP endpoint requires one.'
						}
					>
						<Input
							value={apiKey}
							onChange={event => setApiKey(event.target.value)}
							placeholder={
								keyField === 'key'
									? 'Paste your API key'
									: keyField === 'token'
										? 'Paste your token'
										: 'Optional'
							}
						/>
					</Field>
				)}
			</div>
			{usesRemoteHttp(url) && (
				<StatusBanner state="warn" title="Unencrypted connection">
					{httpWarning}
				</StatusBanner>
			)}
			<ClientRecipeBody recipe={recipe} />
		</>
	);
}

export function mcpClientRecipes(args: {
	url: string;
	serverName: string;
	bearerToken: string;
}): ClientRecipe[] {
	const authHeader = args.bearerToken ? `Bearer ${args.bearerToken}` : '';
	const headersObj = authHeader ? { Authorization: authHeader } : undefined;
	const continuation = '\\';
	const shellName = shellQuote(args.serverName);
	const shellUrl = shellQuote(args.url);
	const yamlName = JSON.stringify(args.serverName);
	const shellHeader = authHeader
		? ` ${continuation}\n  --header ${shellQuote(`Authorization: ${authHeader}`)}`
		: '';
	const codexCommand = `codex mcp add ${shellName} --url ${shellUrl}`;
	const codexCli = args.bearerToken
		? `export AGENTGATEWAY_MCP_TOKEN=${shellQuote(args.bearerToken)}\n${codexCommand} --bearer-token-env-var AGENTGATEWAY_MCP_TOKEN`
		: codexCommand;
	const codexTomlAuth = args.bearerToken
		? '\n# bearer_token_env_var = "AGENTGATEWAY_MCP_TOKEN"'
		: '';
	const gooseYamlHeaders = authHeader
		? `\n    headers:\n      Authorization: ${JSON.stringify(authHeader)}`
		: '';
	const continueYamlHeaders = authHeader
		? `\n    requestOptions:\n      headers:\n        Authorization: ${JSON.stringify(authHeader)}`
		: '';

	return [
		{
			id: 'claude-code',
			title: 'Claude Code',
			description: 'Register agentgateway as a remote HTTP MCP server in Claude Code.',
			icon: 'claude',
			language: 'bash',
			code: `claude mcp add --transport http ${shellName} ${shellUrl}${shellHeader}`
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
			code: `${codexCli}

# Or add to ~/.codex/config.toml:
# [mcp_servers.${tomlKey(args.serverName)}]
# url = ${JSON.stringify(args.url)}${codexTomlAuth}`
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
			id: 'github-copilot',
			title: 'GitHub Copilot',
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
					Add this server under <code>mcp</code> in <code>~/.config/opencode/opencode.json</code>.
				</Fragment>,
				<Fragment key="run">Restart OpenCode.</Fragment>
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
  ${yamlName}:
    name: ${yamlName}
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
			code: `name: ${yamlName}
version: 0.0.1
schema: v1
mcpServers:
  - name: ${yamlName}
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
  --server-url ${shellUrl}${shellHeader}`
		}
	];
}

function tomlKey(name: string) {
	return /^[A-Za-z0-9_-]+$/.test(name) ? name : JSON.stringify(name);
}
