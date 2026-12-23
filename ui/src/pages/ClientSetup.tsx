import { Link } from '@tanstack/react-router';
import { Button, Input } from 'antd';
import { ArrowLeft, GitBranch } from 'lucide-react';
import type { ReactElement, ReactNode } from 'react';
import { Fragment, useMemo, useState } from 'react';

import claudeIcon from '@/assets/claude-color.svg';
import codexIcon from '@/assets/codex-color.svg';
import continueIcon from '@/assets/continue.svg';
import curlIcon from '@/assets/curl.svg';
import cursorIcon from '@/assets/cursor.svg';
import gooseIcon from '@/assets/goose.svg';
import mcpIcon from '@/assets/mcp.svg';
import opencodeIcon from '@/assets/opencode.svg';
import piIcon from '@/assets/pi.svg';
import githubCopilotIcon from '@/assets/providers/copilot.svg';
import windsurfIcon from '@/assets/windsurf.svg';
import { claudeSubscriptionWarning } from '@/claudeSubscription';
import {
	clientCallbacks,
	httpWarning,
	shellQuote,
	usesRemoteHttp,
	validClientUrl
} from '@/clientSetup';
import { ClientCode } from '@/components/ClientCode';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import {
	Dropdown,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	SegmentedControl,
	StatusBanner
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { WildcardModelSelector } from '@/components/WildcardModelSelector';
import { providerLabel } from '@/config';
import { llmGatewayOrigin } from '@/gatewayUrls';
import {
	useConfigDumpMode,
	useConfigResourcesByKind,
	useLlmClientData,
	useRuntimeInfo
} from '@/hooks';
import { modelLabel, modelMatchHeaders, modelOptionValue, modelSubtitle } from '@/modelLabel';
import {
	catalogProviderName,
	isWildcardModelName,
	modelProviderLabel,
	resolveModelName,
	wildcardMatchesModel,
	wildcardModelPrefix
} from '@/modelResolution';
import { DesktopSetup } from '@/pages/ClientDesktop';
import { McpClientSection, mcpClientRecipes } from '@/pages/McpClientSetup';
import { requestableDumpModelNames } from '@/pages/models/dumpModels';
import { useModelRoutingPreview } from '@/pages/models/ModelRoutingPreview';
import { clientOAuth, NativeOAuthSetup } from '@/pages/OAuthSetup';
import type { LlmModel, LlmProvider, ProviderName } from '@/types';

export type ClientRecipe = {
	id: string;
	title: string;
	description: string;
	icon:
		| 'claude'
		| 'codex'
		| 'continue'
		| 'curl'
		| 'cursor'
		| 'copilot'
		| 'goose'
		| 'mcp'
		| 'opencode'
		| 'pi'
		| 'windsurf';
	provider?: ProviderName;
	// Each step is a <Fragment key=...>: ClientRecipeCard keys its list items by step.key.
	steps?: ReactElement[];
	language: string;
	filename?: string;
	code: string;
};

const clientGroups = [
	{ title: 'Coding agents', clients: ['claude-code', 'codex', 'opencode', 'pi', 'goose'] },
	{
		title: 'Editors and desktop apps',
		clients: ['cursor', 'github-copilot', 'windsurf', 'continue', 'claude-desktop', 'devin-desktop']
	},
	{
		title: 'Command line and SDKs',
		clients: ['curl', 'openai-js', 'openai-python', 'mcp-inspector']
	}
];

type RequestModelOption =
	| {
			kind: 'model';
			name: string;
			config: LlmModel;
			icon: ReactNode;
			searchText: string;
	  }
	| { kind: 'virtual'; name: string; icon: ReactNode; searchText: string };

export function ClientSetupPage() {
	const mode = useConfigDumpMode();
	// XDS mode has no local LLM config: models come from the config dump instead.
	const dumpMode = mode.data?.mode === 'dump';
	const runtime = useRuntimeInfo();
	const hasLlm = dumpMode || (runtime.data?.config?.llm ?? true);
	const hasMcp = !dumpMode && (runtime.data?.config?.mcp ?? true);
	const {
		models,
		virtualModels,
		providers,
		acceptsKeys,
		requiresCredential,
		policiesHidden,
		modelsHidden,
		isLoading: modelsLoading,
		error: configDataError
	} = useLlmClientData({ enabled: !dumpMode, loadKeys: false });
	const dumpModelNames = useMemo(
		() => (dumpMode ? requestableDumpModelNames(mode.data?.dump?.models ?? []) : []),
		[dumpMode, mode.data]
	);
	const modelOptions = useMemo(
		() => [
			...models.map((item, index) => ({
				kind: 'model' as const,
				name: item.name,
				value: modelOptionValue(models, index),
				description: modelSubtitle(item) || undefined,
				icon: <ProviderIcon provider={modelProviderLabel(item, providers) as ProviderName} />,
				searchText: `${item.name} ${modelProviderLabel(item, providers)} ${providerLabel(item.provider)}`,
				config: item
			})),
			...virtualModels.map(item => ({
				kind: 'virtual' as const,
				name: item.name,
				value: item.name,
				description: 'Virtual model',
				icon: <GitBranch size={16} />,
				searchText: `${item.name} virtual`
			}))
		],
		[models, providers, virtualModels]
	);

	// The proxy does not know its externally reachable URL in XDS mode, so there is nothing to derive.
	const defaults = runtime.data?.ui.clientSetup?.llm;
	const derivedBaseUrl = dumpMode ? (defaults?.baseUrl ?? '') : llmGatewayOrigin(runtime.data);
	const [manualBaseUrl, setManualBaseUrl] = useState('');
	const [model, setModel] = useState('');
	const [specificOverride, setSpecificModel] = useState<string>();
	const [useKey, setUseKey] = useState(false);
	const [integration, setIntegration] = useState('');
	const supportedOAuth = [
		'codex',
		'claude-code',
		'claude-desktop',
		'github-copilot',
		'opencode',
		'pi'
	].includes(integration);

	const codex = integration === 'codex';
	const openCode = integration === 'opencode';
	const codexAuth = clientOAuth(defaults?.oauth, true);
	const issuerAuth = clientOAuth(defaults?.oauth, false);
	const available = supportedOAuth && (codex ? codexAuth : issuerAuth);
	const signIn = !useKey && available;
	const manualModel = dumpMode || !modelOptions.length;
	const first = modelOptions[0];
	const defaultPattern =
		first?.kind === 'model' && isWildcardModelName(first.name) ? first : undefined;
	const selectedModelOption =
		openCode || manualModel
			? undefined
			: (modelOptions.find(item => item.value === model) ?? defaultPattern);
	const selectedModel = selectedModelOption?.value ?? (manualModel ? model : '');
	const selectedModelConfig =
		selectedModelOption?.kind === 'model' ? selectedModelOption.config : undefined;
	const selectedCatalogProvider = selectedModelConfig
		? catalogProviderName(selectedModelConfig.provider, providers)
		: null;
	const { suggested } = useModelRoutingPreview({
		model: selectedModelConfig,
		providers,
		provider: selectedCatalogProvider,
		otherModels: models
	});
	const specificModel = specificOverride ?? suggested ?? '';
	const effectiveBaseUrl = derivedBaseUrl || manualBaseUrl;
	const urls = [effectiveBaseUrl];
	if (signIn) {
		urls.push(signIn.issuer);
		if (integration === 'codex') urls.push(signIn.authorizationUrl, signIn.tokenUrl);
	}
	// In XDS mode the name is typed or picked directly, so there is no model config to resolve.
	const requestModel = manualModel
		? dumpRequestModel(selectedModel, specificModel)
		: clientSetupRequestModel(selectedModelOption, selectedModel, specificModel, providers);
	const matchHeaders = selectedModelConfig ? modelMatchHeaders(selectedModelConfig) : {};
	const matchHeadersText = Object.entries(matchHeaders)
		.map(([name, value]) => `${name}: ${value}`)
		.join(', ');
	const matchHeadersHint = matchHeadersText
		? `Clients must send ${matchHeadersText} to reach this model.`
		: undefined;
	const showModelField = !defaultPattern || modelOptions.length > 1;
	const recipes = hasLlm
		? clientRecipes({
				baseUrl: effectiveBaseUrl,
				model: requestModel || 'model',
				apiKey:
					useKey || acceptsKeys || requiresCredential || policiesHidden || dumpMode
						? '<...your api key...>'
						: '',
				openCodeAuth: openCode && signIn ? signIn : undefined,
				headers: matchHeaders
			})
		: [];
	const mcpRecipes = hasMcp
		? mcpClientRecipes({ url: '', serverName: 'agentgateway', bearerToken: '' })
		: [];
	const clientTile = (id: string) =>
		recipes.find(recipe => recipe.id === id) ?? mcpRecipes.find(recipe => recipe.id === id);
	const activeClient = clientTile(integration);
	const activeRecipe = recipes.find(recipe => recipe.id === integration);
	const mcpClient = mcpRecipes.some(recipe => recipe.id === integration);
	const validBase = validClientUrl(effectiveBaseUrl);
	const ready = openCode || (!!requestModel && !requestModel.includes('<model>'));
	const canSuggestSignIn =
		runtime.data?.config?.ui &&
		runtime.data.ui.gatewayMode === 'standalone' &&
		runtime.data.ui.configStoreMode !== 'readOnly' &&
		(!integration || supportedOAuth);
	const uiPolicies = useConfigResourcesByKind('ui.policy', { enabled: !!canSuggestSignIn });
	const uiSso =
		runtime.data?.user?.canLogout ||
		uiPolicies.data?.resources.some(
			row =>
				row.id === 'oidc' ||
				(row.id === 'requireAuthentication' &&
					Array.isArray(row.value) &&
					row.value.includes('oidc'))
		);
	const missingClient = activeRecipe ? !available : !codexAuth || !issuerAuth;
	const base = effectiveBaseUrl.replace(/\/+$/, '');
	return (
		<div className="page-stack llm-client-setup">
			<PageHeader
				title="Client Setup"
				description="Connect coding agents, editors and SDKs to the gateway's models and MCP tools."
			/>
			{configDataError && (
				<StatusBanner state="bad" title="Configuration API unavailable">
					{configDataError.message}
				</StatusBanner>
			)}
			{!hasLlm && !hasMcp ? (
				<StatusBanner state="info" title="Nothing to connect yet">
					Set up LLM or MCP access first.
				</StatusBanner>
			) : !activeClient ? (
				<Panel>
					{clientGroups.map(group => (
						<div className="client-group" key={group.title}>
							<h4>{group.title}</h4>
							<div className="client-grid">
								{group.clients.map(id => {
									const recipe = clientTile(id);
									if (!recipe) return null;
									return (
										<button
											key={id}
											type="button"
											className="provider-tile"
											onClick={() => {
												// Claude Code refuses to sign in to an http:// gateway.
												setUseKey(id === 'claude-code' && /^http:/i.test(effectiveBaseUrl));
												setIntegration(id);
											}}
										>
											<ClientSetupIcon recipe={recipe} />
											{recipe.title}
										</button>
									);
								})}
							</div>
						</div>
					))}
				</Panel>
			) : (
				<Panel className="client-recipe-card">
					<Button
						type="text"
						icon={<ArrowLeft size={15} />}
						onClick={() => {
							setIntegration('');
						}}
					>
						All clients
					</Button>
					<div className="client-recipe-header">
						<ClientSetupIcon recipe={activeClient} />
						<h3>Connect {activeClient.title}</h3>
					</div>
					{activeRecipe && (
						<details className="client-section" open>
							<summary>Models</summary>
							<div className="client-section-body">
								{available && (
									<div className="client-fields">
										<FieldGroup label="Sign-in method">
											<SegmentedControl
												ariaLabel="Sign-in method"
												value={useKey ? 'key' : 'browser'}
												onChange={value => setUseKey(value === 'key')}
												options={[
													{ value: 'browser', label: 'Browser sign-in' },
													{ value: 'key', label: 'API key' }
												]}
											/>
										</FieldGroup>
									</div>
								)}
								{!dumpMode && !ready && !modelOptions.length && !modelsLoading && (
									<span className="muted">
										{modelsHidden ? (
											'Ask your team for the model name.'
										) : (
											<>
												Enter a model name or <Link to="/llm/models">add a model</Link>.
											</>
										)}
									</span>
								)}
								{!openCode && (
									<div className="client-fields">
										{showModelField && (
											<FieldGroup label="Model" hint={matchHeadersHint}>
												{manualModel ? (
													<FreeformCombobox
														ariaLabel="Model"
														value={selectedModel}
														options={dumpModelNames}
														onChange={value => {
															setSpecificModel(undefined);
															setModel(value);
														}}
														placeholder="Select or type a model"
														emptyText="Type a model name"
													/>
												) : (
													<Dropdown
														ariaLabel="Model"
														value={selectedModel}
														allowEmpty
														placeholder="Choose a model"
														searchable
														options={modelOptions.map(item => ({
															value: item.value,
															label: item.kind === 'model' ? modelLabel(item.config) : item.name,
															description: item.description,
															icon: item.icon,
															searchText: item.searchText
														}))}
														onChange={value => {
															setModel(value);
															setSpecificModel(undefined);
														}}
													/>
												)}
											</FieldGroup>
										)}
										{manualModel && isWildcardModelName(selectedModel) ? (
											<Field label="Specific model" hint="Enter the model name after the prefix.">
												{(id, hintId) => (
													<div className="target-resolved-composite">
														{wildcardModelPrefix(selectedModel) ? (
															<span className="target-prefix">
																{wildcardModelPrefix(selectedModel)}
															</span>
														) : null}
														<Input
															id={id}
															aria-label="Specific model"
															aria-describedby={hintId}
															value={specificModel}
															onChange={event => setSpecificModel(event.target.value)}
															placeholder="Model name"
														/>
													</div>
												)}
											</Field>
										) : null}
										{selectedModelConfig && isWildcardModelName(selectedModelConfig.name) ? (
											<Field
												label="Specific model"
												hint={
													(!showModelField && matchHeadersHint) ||
													(specificModel ? undefined : 'Choose a model or type its name.')
												}
											>
												{(id, hintId) => (
													<WildcardModelSelector
														id={id}
														ariaLabel="Specific model"
														aria-describedby={hintId}
														model={selectedModelConfig}
														value={specificModel}
														provider={selectedCatalogProvider}
														onChange={setSpecificModel}
														placeholder="Select or type a model"
													/>
												)}
											</Field>
										) : null}
									</div>
								)}
								{!derivedBaseUrl && (
									<div className="client-fields">
										<Field
											label="Gateway base URL"
											hint="Enter the URL your clients use, including any route prefix."
										>
											<Input
												value={effectiveBaseUrl}
												onChange={event => {
													setManualBaseUrl(event.target.value);
												}}
												placeholder="https://gateway.example.com"
											/>
										</Field>
										{!validBase && (
											<span role="alert">
												{effectiveBaseUrl
													? 'Use an HTTP or HTTPS URL without credentials, query parameters or a fragment.'
													: 'Enter the gateway base URL'}
											</span>
										)}
									</div>
								)}
								{urls.some(usesRemoteHttp) && (
									<StatusBanner state="warn" title="Unencrypted connection">
										{httpWarning}
									</StatusBanner>
								)}
								{claudeSubscriptionWarning(selectedModelConfig, providers) && (
									<StatusBanner state="warn" title="Claude subscription key detected">
										{claudeSubscriptionWarning(selectedModelConfig, providers)}
									</StatusBanner>
								)}
								{validBase &&
									ready &&
									(!signIn || openCode ? (
										<ClientRecipeBody recipe={activeRecipe} />
									) : codex || integration === 'claude-code' ? (
										<NativeOAuthSetup
											codex={codex}
											baseUrl={base}
											model={requestModel}
											auth={signIn}
										/>
									) : (
										<DesktopSetup
											client={integration}
											baseUrl={base}
											model={requestModel}
											{...signIn}
										/>
									))}
							</div>
						</details>
					)}
					{mcpClient && (
						<details className="client-section" open>
							<summary>MCP tools</summary>
							<div className="client-section-body">
								<McpClientSection client={integration} />
							</div>
						</details>
					)}
				</Panel>
			)}
			{canSuggestSignIn && uiSso && missingClient && (
				<small className="muted">
					<Link to="/settings/client-setup">
						{issuerAuth && !codexAuth ? 'Set up Codex sign-in' : 'Set up client sign-in'}
					</Link>
				</small>
			)}
		</div>
	);
}

/**
 * XDS mode has no model config to resolve against. A dump name can be a pattern
 * (`gpt-*`, `*-latest` or `*`), and a client cannot request a pattern, so the
 * concrete part is typed in and appended to the prefix, as in standalone mode.
 */
function dumpRequestModel(selectedModel: string, specificModel: string) {
	if (!isWildcardModelName(selectedModel)) return selectedModel.trim();
	const prefix = wildcardModelPrefix(selectedModel);
	const suffix = specificModel.trim();
	return suffix ? `${prefix}${suffix}` : `${prefix}<model>`;
}

function clientSetupRequestModel(
	option: RequestModelOption | undefined,
	selectedModel: string,
	specificModel: string,
	providers: LlmProvider[]
) {
	if (!option) return '';
	if (option.kind === 'virtual') return selectedModel;
	if (!isWildcardModelName(option.config.name))
		return resolveModelName(option.config, specificModel, providers);
	const normalized = normalizedClientSpecificModel(option.config, specificModel);
	if (normalized) return resolveModelName(option.config, normalized, providers);
	return option.config.name.replace('*', '<model>');
}

function normalizedClientSpecificModel(model: LlmModel, specificModel: string) {
	const trimmed = specificModel.trim();
	return wildcardMatchesModel(model.name, trimmed) ? trimmed : '';
}

export function ClientRecipeBody(props: { recipe: ClientRecipe }) {
	const { language, code, filename } = props.recipe;
	return (
		<>
			<div>{props.recipe.description}</div>
			{props.recipe.steps?.length ? (
				<ol className="client-recipe-steps">
					{props.recipe.steps.map(step => (
						<li key={step.key}>{step}</li>
					))}
				</ol>
			) : null}
			{code && <ClientCode code={code} language={language} filename={filename} />}
		</>
	);
}

function clientRecipes(args: {
	baseUrl: string;
	model: string;
	apiKey: string;
	headers?: Record<string, string>;
	openCodeAuth?: ReturnType<typeof clientOAuth>;
}): ClientRecipe[] {
	const base = args.baseUrl.replace(/\/$/, '');
	const v1 = `${base}/v1`;
	const completions = `${v1}/chat/completions`;
	const requiredApiKey = args.apiKey || 'dummy_key';
	const continuation = '\\';
	const curlAuthorization = args.apiKey
		? `  -H ${shellQuote(`Authorization: Bearer ${args.apiKey}`)} ${continuation}\n`
		: '';
	// Single quotes keep the shell from expanding `$` or backticks in header values.
	const curlMatchHeaders = Object.entries(args.headers ?? {})
		.map(([name, value]) => `  -H ${shellQuote(`${name}: ${value}`)} ${continuation}\n`)
		.join('');
	const auth = args.openCodeAuth;
	const openCodeKey = !auth && args.apiKey;
	const continueApiKey = args.apiKey
		? `
    apiKey: ${JSON.stringify(args.apiKey)}`
		: '';
	return [
		{
			id: 'curl',
			title: 'curl',
			description: 'Run this command in your terminal to send a chat request.',
			icon: 'curl',
			language: 'bash',
			code: `curl ${shellQuote(completions)} ${continuation}
${curlAuthorization}${curlMatchHeaders}  -H "Content-Type: application/json" ${continuation}
  -d ${shellQuote(JSON.stringify({ model: args.model, messages: [{ role: 'user', content: 'Hello from agentgateway' }] }, null, 2))}`
		},
		{
			id: 'claude-code',
			title: 'Claude Code',
			description: 'Run these commands in the shell where you start Claude Code.',
			icon: 'claude',
			language: 'bash',
			code: `export ANTHROPIC_AUTH_TOKEN=${shellQuote(requiredApiKey)}
export ANTHROPIC_BASE_URL=${shellQuote(base)}

claude --model ${shellQuote(args.model)}`
		},
		{
			id: 'claude-desktop',
			title: 'Claude Desktop',
			description: 'Connect Claude Desktop to agentgateway using third-party inference settings.',
			icon: 'claude',
			steps: [
				<Fragment key="developer-mode">
					Open Claude Desktop and enable developer mode: <strong>Help</strong> &gt;{' '}
					<strong>Troubleshooting</strong> &gt; <strong>Enable Developer Mode</strong>.
				</Fragment>,
				<Fragment key="relaunch">
					Fully quit and relaunch Claude Desktop. A new <strong>Developer</strong> menu appears in
					the menu bar.
				</Fragment>,
				<Fragment key="configure-gateway">
					Open <strong>Developer</strong> &gt; <strong>Configure Third-Party Inference</strong> &gt;{' '}
					<strong>Gateway</strong>.
				</Fragment>,
				<Fragment key="enter-key">
					Enter the gateway URL and API key, save, then restart Claude Desktop.
				</Fragment>
			],
			language: 'text',
			code: `Gateway URL: ${base}
API Key: ${requiredApiKey}`
		},
		{
			id: 'codex',
			title: 'Codex CLI',
			description: args.apiKey
				? 'Replace the placeholder with your gateway API key, then run these commands in your project folder.'
				: 'Run this command in your project folder to start Codex.',
			icon: 'codex',
			language: 'bash',
			code: `${args.apiKey ? `export AGENTGATEWAY_API_KEY=${shellQuote(args.apiKey)}\n\n` : ''}codex --model ${shellQuote(args.model)} \\
  -c 'model_provider="gateway"' \\
  -c 'model_providers.gateway.name="Agentgateway"' \\
${args.apiKey ? `  -c 'model_providers.gateway.env_key="AGENTGATEWAY_API_KEY"' ${continuation}\n` : ''}  -c ${shellQuote(`model_providers.gateway.base_url=${JSON.stringify(v1)}`)}`
		},
		{
			id: 'opencode',
			title: 'OpenCode',
			description: 'OpenCode automatically discovers your gateway models.',
			icon: 'opencode',
			steps: [
				<Fragment key="create-config">
					Save the file as <code>~/.config/opencode/opencode.json</code>. If you already have an
					OpenCode config, add the <code>agentgateway</code> entry under{' '}
					{auth && (
						<>
							<code>identities</code> and{' '}
						</>
					)}
					<code>providers</code> in that file.
				</Fragment>,
				<Fragment key="run">
					{openCodeKey ? (
						<>
							Replace the placeholder with your API key and run these commands in a terminal.
							<ClientCode
								language="bash"
								code={`export AGENTGATEWAY_API_KEY=${shellQuote(args.apiKey)}\nopencode`}
							/>
						</>
					) : (
						<>
							Run <code>opencode</code>.
						</>
					)}
				</Fragment>,
				...(auth
					? [
							<Fragment key="sign-in">
								Type <code>/connect</code>, choose <strong>Agentgateway</strong> and sign in through
								your browser.
							</Fragment>
						]
					: [])
			],
			language: 'json',
			filename: 'opencode.json',
			code: JSON.stringify(
				{
					$schema: 'https://opencode.ai/config.json',
					identities: auth
						? {
								agentgateway: {
									type: 'oidc',
									name: 'Agentgateway',
									issuer: auth.issuer,
									client_id: auth.clientId,
									scope: auth.scopes,
									callback_port: clientCallbacks.codexAndOpenCode.port
								}
							}
						: undefined,
					providers: {
						agentgateway: {
							name: 'Agentgateway',
							package: '@opencode/ai/providers/openai-compatible/responses',
							settings: {
								baseURL: v1,
								apiKey: openCodeKey ? '{env:AGENTGATEWAY_API_KEY}' : undefined
							},
							identity: auth ? 'agentgateway' : undefined,
							discovery: { format: 'openrouter' }
						}
					}
				},
				null,
				2
			)
		},
		{
			id: 'pi',
			title: 'Pi',
			description: 'Connect Pi to agentgateway using the Responses API.',
			icon: 'pi',
			steps: [
				<Fragment key="add-config">
					Add this configuration to <code>~/.pi/agent/models.json</code>. If the file exists, merge
					the <code>agentgateway</code> entry into its <code>providers</code> object.
				</Fragment>,
				<Fragment key="select-model">
					Start <code>pi</code>, then use <code>/model</code> to select <code>{args.model}</code>{' '}
					under <code>agentgateway</code>.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					providers: {
						agentgateway: {
							baseUrl: v1,
							api: 'openai-responses',
							apiKey: requiredApiKey,
							models: [{ id: args.model }]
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
			description: 'Connect Goose to agentgateway using its OpenAI provider.',
			icon: 'goose',
			steps: [
				<Fragment key="configure">
					Run <code>goose configure</code> &gt; <strong>Configure Providers</strong> &gt;{' '}
					<strong>OpenAI</strong>, or export the variables below before starting a session.
				</Fragment>,
				<Fragment key="persist">
					To persist the settings, add them to <code>~/.config/goose/config.yaml</code>.
				</Fragment>,
				<Fragment key="custom-model">
					<code>goose configure</code> cannot enter custom model names; set <code>GOOSE_MODEL</code>{' '}
					in <code>config.yaml</code> for models missing from the provider list.
				</Fragment>
			],
			language: 'bash',
			code: `export GOOSE_PROVIDER=openai
export GOOSE_MODEL=${shellQuote(args.model)}
export OPENAI_HOST=${shellQuote(base)}
export OPENAI_BASE_PATH=v1/chat/completions
# Goose requires a non-empty key; the gateway holds the real provider credentials.
export OPENAI_API_KEY=${shellQuote(requiredApiKey)}

goose session`
		},
		{
			id: 'cursor',
			title: 'Cursor',
			description: 'Connect Cursor to agentgateway using the OpenAI base URL override.',
			icon: 'cursor',
			steps: [
				<Fragment key="open-settings">
					Open <strong>Cursor Settings</strong> &gt; <strong>Models</strong>.
				</Fragment>,
				<Fragment key="override-url">
					Enable <strong>Override OpenAI Base URL</strong> and set it to <code>{base}</code>.
				</Fragment>,
				<Fragment key="add-model">
					Add <code>{args.model}</code> as a custom model, then test from <strong>Ask</strong> or{' '}
					<strong>Plan</strong> mode.
				</Fragment>
			],
			language: 'text',
			code: `Override OpenAI Base URL: ${base}
OpenAI API Key: ${requiredApiKey}
Custom model: ${args.model}`
		},
		{
			id: 'github-copilot',
			title: 'GitHub Copilot',
			description:
				'Use agentgateway models in GitHub Copilot Chat in VS Code. Inline code suggestions keep using GitHub’s models.',
			icon: 'copilot',
			steps: [
				<Fragment key="add-endpoint">
					In VS Code, open the Command Palette and run <strong>Chat: Manage Language Models</strong>
					. Select <strong>Add Models</strong>, then <strong>Custom Endpoint</strong>.
				</Fragment>,
				<Fragment key="enter-key">
					Name it <code>agentgateway</code>, paste{' '}
					{args.apiKey ? 'your API key' : 'any value as the API key'}, and choose{' '}
					<strong>Chat Completions</strong>.
				</Fragment>,
				<Fragment key="edit-models">
					VS Code opens <code>chatLanguageModels.json</code>. Keep the <code>apiKey</code> line it
					created, replace the rest of the entry with the settings below, and save.
				</Fragment>,
				<Fragment key="select-model">
					Pick <code>{args.model}</code> in the Chat model picker. Restart VS Code if it
					doesn&apos;t appear.
				</Fragment>,
				<Fragment key="business">
					On Copilot Business or Enterprise, an organization admin must first enable the{' '}
					<strong>Bring Your Own Language Model Key in VS Code</strong> policy on GitHub.com.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					name: 'agentgateway',
					vendor: 'customendpoint',
					apiType: 'chat-completions',
					models: [
						{
							id: args.model,
							name: args.model,
							url: completions,
							toolCalling: true
						}
					]
				},
				null,
				2
			)
		},
		{
			id: 'continue',
			title: 'Continue',
			description: 'Connect Continue to agentgateway using an OpenAI-compatible model.',
			icon: 'continue',
			steps: [
				<Fragment key="add-config">
					Add this configuration to <code>~/.continue/config.yaml</code>. If the file exists, add
					the model to its <code>models</code> list.
				</Fragment>,
				<Fragment key="select-model">
					Save the file, then select <strong>agentgateway</strong> in the Continue model selector.
				</Fragment>
			],
			language: 'text',
			code: `name: agentgateway
version: 0.0.1
schema: v1
models:
  - name: agentgateway
    provider: openai
    model: ${JSON.stringify(args.model)}
    apiBase: ${JSON.stringify(v1)}${continueApiKey}`
		},
		{
			id: 'devin-desktop',
			title: 'Devin Desktop',
			description: 'Connect the Claude Agent in Devin Desktop (formerly Windsurf) to agentgateway.',
			icon: 'windsurf',
			steps: [
				<Fragment key="open-settings">
					Run <strong>Preferences: Open User Settings (JSON)</strong> in Devin Desktop and merge
					this configuration into it.
				</Fragment>,
				<Fragment key="select-claude-agent">
					Restart Devin Desktop, open a new agent tab, and select <strong>Claude Agent</strong>.
					Cascade, the built-in agent, does not use these settings.
				</Fragment>
			],
			language: 'json',
			code: JSON.stringify(
				{
					'devin.acp.enabledAgents': { 'claude-acp': true },
					'devin.acp.agentEnv': {
						'claude-acp': {
							ANTHROPIC_BASE_URL: base,
							ANTHROPIC_AUTH_TOKEN: requiredApiKey,
							ANTHROPIC_MODEL: args.model
						}
					}
				},
				null,
				2
			)
		},
		{
			id: 'openai-js',
			title: 'OpenAI JavaScript SDK',
			description: 'Call agentgateway using the OpenAI JavaScript SDK.',
			icon: 'codex',
			provider: 'openai',
			language: 'ts',
			code: `import OpenAI from "openai";

const client = new OpenAI({
  apiKey: ${JSON.stringify(requiredApiKey)},
  baseURL: ${JSON.stringify(v1)},
});

const response = await client.chat.completions.create({
  model: ${JSON.stringify(args.model)},
  messages: [{ role: "user", content: "Hello from agentgateway" }],
});

console.log(response.choices[0]?.message?.content);`
		},
		{
			id: 'openai-python',
			title: 'OpenAI Python SDK',
			description: 'Call agentgateway using the OpenAI Python SDK.',
			icon: 'codex',
			provider: 'openai',
			language: 'python',
			code: `from openai import OpenAI

client = OpenAI(
    api_key=${JSON.stringify(requiredApiKey)},
    base_url=${JSON.stringify(v1)},
)

response = client.chat.completions.create(
    model=${JSON.stringify(args.model)},
    messages=[{"role": "user", "content": "Hello from agentgateway"}],
)

print(response.choices[0].message.content)`
		}
	];
}

const clientIcons: Record<ClientRecipe['icon'], string> = {
	claude: claudeIcon,
	codex: codexIcon,
	continue: continueIcon,
	copilot: githubCopilotIcon,
	curl: curlIcon,
	cursor: cursorIcon,
	goose: gooseIcon,
	mcp: mcpIcon,
	opencode: opencodeIcon,
	pi: piIcon,
	windsurf: windsurfIcon
};

function ClientSetupIcon(props: { recipe: ClientRecipe }) {
	return (
		<span className="client-svg-icon">
			{props.recipe.provider ? (
				<ProviderIcon provider={props.recipe.provider} />
			) : (
				<img src={clientIcons[props.recipe.icon]} alt="" aria-hidden="true" />
			)}
		</span>
	);
}
