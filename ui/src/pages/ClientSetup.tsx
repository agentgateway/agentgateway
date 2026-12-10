import { Input } from 'antd';
import { Code2, GitBranch, KeyRound, Terminal } from 'lucide-react';
import type { ReactElement, ReactNode } from 'react';
import { Fragment, useMemo, useState } from 'react';

import claudeIcon from '@/assets/claude-color.svg';
import codexIcon from '@/assets/codex-color.svg';
import continueIcon from '@/assets/continue.svg';
import curlIcon from '@/assets/curl.svg';
import cursorIcon from '@/assets/cursor.svg';
import gooseIcon from '@/assets/goose.svg';
import opencodeIcon from '@/assets/opencode.svg';
import piIcon from '@/assets/pi.svg';
import githubCopilotIcon from '@/assets/providers/copilot.svg';
import windsurfIcon from '@/assets/windsurf.svg';
import { claudeSubscriptionWarning } from '@/claudeSubscription';
import { CopyButton } from '@/components/CopyButton';
import { FreeformCombobox } from '@/components/FreeformCombobox';
import {
	Dropdown,
	Field,
	FieldGroup,
	PageHeader,
	Panel,
	StatusBanner
} from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import { WildcardModelSelector } from '@/components/WildcardModelSelector';
import { providerLabel } from '@/config';
import { contentKeys } from '@/contentKeys';
import { hasKeyValue, keyLabel, maskKey } from '@/credentialDisplay';
import { llmGatewayOrigin } from '@/gatewayUrls';
import { useConfigDumpMode, useLlmClientData, useRuntimeInfo } from '@/hooks';
import { tr } from '@/i18n';
import { modelLabel, modelMatchHeaders, modelOptionValue, modelSubtitle } from '@/modelLabel';
import {
	catalogProviderName,
	isWildcardModelName,
	modelProviderLabel,
	resolveModelName,
	wildcardMatchesModel,
	wildcardModelPrefix
} from '@/modelResolution';
import { requestableDumpModelNames } from '@/pages/models/dumpModels';
import type { LlmModel, LlmProvider, ProviderName } from '@/types';

type ClientRecipe = {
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
		| 'opencode'
		| 'pi'
		| 'windsurf';
	provider?: ProviderName;
	// Each step is a <Fragment key=...>: ClientRecipeCard keys its list items by step.key.
	steps?: ReactElement[];
	language: string;
	code: string;
};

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
	const {
		models,
		virtualModels,
		providers,
		apiKeys,
		modelsHidden,
		isLoading: modelsLoading,
		error: configDataError
	} = useLlmClientData({ enabled: !dumpMode });
	const dumpModelNames = useMemo(
		() => (dumpMode ? requestableDumpModelNames(mode.data?.dump?.models ?? []) : []),
		[dumpMode, mode.data]
	);
	const virtualModelLabel = tr('llmOps.shared.virtualModel');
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
				description: virtualModelLabel,
				icon: <GitBranch size={16} />,
				searchText: `${item.name} virtual`
			}))
		],
		[models, providers, virtualModels, virtualModelLabel]
	);
	const rawVirtualKeys = useMemo(() => apiKeys.filter(hasKeyValue), [apiKeys]);
	// The proxy does not know its externally reachable URL in XDS mode, so there is nothing to derive.
	const derivedBaseUrl = dumpMode ? '' : llmGatewayOrigin(runtime.data?.config?.endpoints.llm);
	const [baseUrl, setBaseUrl] = useState(derivedBaseUrl);
	const [baseUrlTouched, setBaseUrlTouched] = useState(false);
	const [model, setModel] = useState('');
	const [modelTouched, setModelTouched] = useState(false);
	const [specificModel, setSpecificModel] = useState('');
	const [apiKeyMode, setApiKeyMode] = useState<'saved' | 'raw'>('saved');
	const [selectedKey, setSelectedKey] = useState('');
	const [rawKey, setRawKey] = useState('');
	const [selectedIntegration, setSelectedIntegration] = useState('curl');

	const selectedModel = dumpMode
		? // An edited field keeps what was typed, including an empty value.
			modelTouched
			? model
			: (dumpModelNames[0] ?? '')
		: modelOptions.some(item => item.value === model)
			? model
			: (modelOptions[0]?.value ?? '');
	const selectedModelOption = modelOptions.find(item => item.value === selectedModel);
	const selectedModelConfig =
		selectedModelOption?.kind === 'model' ? selectedModelOption.config : undefined;
	const selectedCatalogProvider = selectedModelConfig
		? catalogProviderName(selectedModelConfig.provider, providers)
		: null;
	const selectedVirtualKey =
		apiKeyMode === 'saved'
			? (rawVirtualKeys.find(item => item.key === selectedKey) ?? rawVirtualKeys[0])
			: undefined;
	const apiKey = selectedVirtualKey?.key ?? rawKey;
	const effectiveBaseUrl = baseUrlTouched ? baseUrl : derivedBaseUrl;
	// In XDS mode the name is typed or picked directly, so there is no model config to resolve.
	const requestModel = dumpMode
		? dumpRequestModel(selectedModel, specificModel)
		: clientSetupRequestModel(selectedModelOption, selectedModel, specificModel, providers);
	const matchHeaders = selectedModelConfig ? modelMatchHeaders(selectedModelConfig) : {};
	const matchHeadersText = Object.entries(matchHeaders)
		.map(([name, value]) => `${name}: ${value}`)
		.join(', ');
	const recipes = clientRecipes({
		baseUrl: effectiveBaseUrl,
		model: requestModel || 'model',
		apiKey,
		headers: matchHeaders
	});
	const activeRecipe = recipes.find(recipe => recipe.id === selectedIntegration) ?? recipes[0];

	return (
		<div className="page-stack">
			<PageHeader
				title={tr('nav.clientSetup')}
				description={tr('llmOps.clientSetup.pageDescription')}
			/>
			{configDataError ? (
				<StatusBanner state="bad" title={tr('llmOps.shared.configApiUnavailable')}>
					{configDataError.message}
				</StatusBanner>
			) : null}
			{dumpMode ? (
				<StatusBanner state="info" title={tr('llmOps.clientSetup.clientOnlyBannerTitle')}>
					{tr('llmOps.clientSetup.clientOnlyBannerBody')}
				</StatusBanner>
			) : null}
			{dumpMode && !dumpModelNames.length && !mode.isLoading ? (
				<StatusBanner state="warn" title={tr('llmOps.clientSetup.dumpNoModelsBannerTitle')}>
					{tr('llmOps.clientSetup.dumpNoModelsBannerBody')}
				</StatusBanner>
			) : null}
			{!dumpMode && modelOptions.length === 0 && !modelsLoading ? (
				modelsHidden ? (
					<StatusBanner state="info" title={tr('llmOps.shared.modelsHiddenTitle')}>
						{tr('llmOps.shared.modelsHiddenBody')}
					</StatusBanner>
				) : (
					<StatusBanner state="warn" title={tr('llmOps.clientSetup.noModelsConfiguredTitle')}>
						{tr('llmOps.clientSetup.noModelsConfiguredBody')}
					</StatusBanner>
				)
			) : null}
			{claudeSubscriptionWarning(selectedModelConfig, providers) ? (
				<StatusBanner state="warn" title={tr('llmOps.shared.claudeSubscriptionWarningTitle')}>
					{tr('llmOps.shared.claudeSubscriptionWarningBody')}
				</StatusBanner>
			) : null}

			<section className="client-setup-layout">
				<Panel className="client-setup-controls">
					<div className="section-heading">
						<h3>{tr('llmOps.clientSetup.connectionTitle')}</h3>
					</div>
					<Field
						label={tr('llmOps.shared.gatewayBaseUrl')}
						hint={
							dumpMode
								? tr('llmOps.clientSetup.dumpBaseUrlHint')
								: tr('llmOps.clientSetup.standaloneBaseUrlHint')
						}
					>
						<Input
							value={effectiveBaseUrl}
							onChange={event => {
								setBaseUrlTouched(true);
								setBaseUrl(event.target.value);
							}}
							placeholder={dumpMode ? 'https://gateway.example.com' : derivedBaseUrl}
						/>
					</Field>
					<FieldGroup
						label={tr('llmOps.shared.model')}
						hint={
							matchHeadersText
								? tr('llmOps.clientSetup.matchHeadersHint', { headers: matchHeadersText })
								: undefined
						}
					>
						{dumpMode ? (
							<FreeformCombobox
								ariaLabel={tr('llmOps.shared.model')}
								value={selectedModel}
								options={dumpModelNames}
								onChange={value => {
									setModelTouched(true);
									setModel(value);
								}}
								placeholder={tr('llmOps.clientSetup.selectOrTypeModel')}
								emptyText={tr('llmOps.clientSetup.dumpNoModelsEmpty')}
							/>
						) : (
							<Dropdown
								ariaLabel={tr('llmOps.shared.model')}
								value={selectedModel}
								placeholder={tr('llmOps.shared.noModels')}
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
									setSpecificModel('');
								}}
							/>
						)}
					</FieldGroup>
					{dumpMode && isWildcardModelName(selectedModel) ? (
						<Field
							label={tr('llmOps.shared.specificModel')}
							hint={tr('llmOps.clientSetup.dumpWildcardHint')}
						>
							{(id, hintId) => (
								<div className="target-resolved-composite">
									{wildcardModelPrefix(selectedModel) ? (
										<span className="target-prefix">{wildcardModelPrefix(selectedModel)}</span>
									) : null}
									<Input
										id={id}
										aria-label={tr('llmOps.shared.specificModel')}
										aria-describedby={hintId}
										value={specificModel}
										onChange={event => setSpecificModel(event.target.value)}
										placeholder={tr('llmOps.clientSetup.modelNamePlaceholder')}
									/>
								</div>
							)}
						</Field>
					) : null}
					{selectedModelConfig && isWildcardModelName(selectedModelConfig.name) ? (
						<Field
							label={tr('llmOps.shared.specificModel')}
							hint={tr('llmOps.shared.wildcardModelHint')}
						>
							{(id, hintId) => (
								<WildcardModelSelector
									id={id}
									ariaLabel={tr('llmOps.shared.specificModel')}
									aria-describedby={hintId}
									model={selectedModelConfig}
									value={specificModel}
									provider={selectedCatalogProvider}
									onChange={setSpecificModel}
									placeholder={tr('llmOps.clientSetup.selectOrTypeModel')}
								/>
							)}
						</Field>
					) : null}
					<FieldGroup label={tr('llmOps.shared.virtualApiKey')}>
						<Dropdown
							ariaLabel={tr('llmOps.shared.virtualApiKey')}
							value={
								apiKeyMode === 'saved' && selectedVirtualKey ? selectedVirtualKey.key : '__raw__'
							}
							options={[
								...rawVirtualKeys.map(item => ({
									value: item.key,
									label: keyLabel(item),
									icon: <KeyRound size={16} />
								})),
								{
									value: '__raw__',
									label: tr('llmOps.shared.rawValue'),
									icon: <Code2 size={16} />
								}
							]}
							onChange={value => {
								if (value === '__raw__') {
									setApiKeyMode('raw');
									return;
								}
								setApiKeyMode('saved');
								setSelectedKey(value);
							}}
						/>
					</FieldGroup>
					{apiKeyMode === 'raw' || rawVirtualKeys.length === 0 ? (
						<Field label={tr('llmOps.shared.rawApiKey')}>
							<Input
								value={rawKey}
								onChange={event => setRawKey(event.target.value)}
								placeholder="agw_sk_..."
							/>
						</Field>
					) : null}
					<div className="client-setup-summary">
						<div>
							<span>{tr('llmOps.clientSetup.summaryBaseUrl')}</span>
							<code>
								{effectiveBaseUrl.trim()
									? `${effectiveBaseUrl.replace(/\/$/, '')}/v1`
									: tr('llmOps.clientSetup.summaryNotSet')}
							</code>
						</div>
						<div>
							<span>{tr('llmOps.shared.model')}</span>
							<code>{requestModel || tr('llmOps.clientSetup.summaryNoModelSelected')}</code>
						</div>
						<div>
							<span>{tr('llmOps.clientSetup.summaryAuth')}</span>
							<code>{apiKey ? `Bearer ${maskKey(apiKey)}` : tr('common.none')}</code>
						</div>
					</div>
				</Panel>

				{effectiveBaseUrl.trim() ? (
					<ClientRecipeCard
						recipe={activeRecipe}
						recipes={recipes}
						selectedIntegration={activeRecipe.id}
						onSelectIntegration={setSelectedIntegration}
					/>
				) : (
					<Panel>
						<StatusBanner state="info" title={tr('llmOps.clientSetup.enterBaseUrlBannerTitle')}>
							{tr('llmOps.clientSetup.enterBaseUrlBannerBody')}
						</StatusBanner>
					</Panel>
				)}
			</section>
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

function ClientRecipeCard(props: {
	recipe: ClientRecipe;
	recipes: ClientRecipe[];
	selectedIntegration: string;
	onSelectIntegration: (value: string) => void;
}) {
	return (
		<Panel className="client-recipe-card">
			<div className="client-recipe-toolbar">
				<FieldGroup label={tr('llmOps.clientSetup.integration')}>
					<Dropdown
						ariaLabel={tr('llmOps.clientSetup.integration')}
						className="client-recipe-select"
						value={props.selectedIntegration}
						options={props.recipes.map(recipe => ({
							value: recipe.id,
							label: recipe.title,
							icon: <ClientSetupIcon recipe={recipe} compact />,
							searchText: `${recipe.title} ${recipe.description}`
						}))}
						onChange={props.onSelectIntegration}
						searchable
					/>
				</FieldGroup>
				<CopyButton value={props.recipe.code} />
			</div>
			<div className="client-recipe-header">
				<ClientSetupIcon recipe={props.recipe} />
				<div>
					<h3>{props.recipe.title}</h3>
					<p>{props.recipe.description}</p>
				</div>
			</div>
			{props.recipe.steps?.length ? (
				<ol className="client-recipe-steps">
					{props.recipe.steps.map(step => (
						<li key={step.key}>{step}</li>
					))}
				</ol>
			) : null}
			<HighlightedCode code={props.recipe.code} language={props.recipe.language} />
		</Panel>
	);
}

function clientRecipes(args: {
	baseUrl: string;
	model: string;
	apiKey: string;
	headers?: Record<string, string>;
}): ClientRecipe[] {
	const base = args.baseUrl.replace(/\/$/, '');
	const v1 = `${base}/v1`;
	const completions = `${v1}/chat/completions`;
	const requiredApiKey = args.apiKey || 'dummy_key';
	const continuation = '\\';
	const curlAuthorization = args.apiKey
		? `  -H ${JSON.stringify(`Authorization: Bearer ${args.apiKey}`)} ${continuation}\n`
		: '';
	// Single quotes keep the shell from expanding `$` or backticks in header values.
	const curlMatchHeaders = Object.entries(args.headers ?? {})
		.map(
			([name, value]) => `  -H '${`${name}: ${value}`.replaceAll("'", `'\\''`)}' ${continuation}\n`
		)
		.join('');
	const openCodeApiKey = args.apiKey
		? `,
        "apiKey": "{env:AGENTGATEWAY_API_KEY}"`
		: '';
	const continueApiKey = args.apiKey
		? `
    apiKey: ${JSON.stringify(args.apiKey)}`
		: '';
	const openCodeApiKeyExport = args.apiKey
		? `

export AGENTGATEWAY_API_KEY=${JSON.stringify(args.apiKey)}  # Alternatively, type /connect to enter your API key.`
		: '';
	return [
		{
			id: 'curl',
			title: 'curl',
			description: tr('llmOps.clientSetup.recipes.curlDescription'),
			icon: 'curl',
			language: 'bash',
			code: `curl ${JSON.stringify(completions)} ${continuation}
${curlAuthorization}${curlMatchHeaders}  -H "Content-Type: application/json" ${continuation}
  -d '{
    "model": "${args.model}",
    "messages": [
      { "role": "user", "content": "Hello from agentgateway" }
    ]
  }'`
		},
		{
			id: 'claude-code',
			title: 'Claude Code',
			description: tr('llmOps.clientSetup.recipes.claudeCodeDescription'),
			icon: 'claude',
			language: 'bash',
			code: `export ANTHROPIC_AUTH_TOKEN=${JSON.stringify(requiredApiKey)}
export ANTHROPIC_BASE_URL=${JSON.stringify(base)}

claude --model ${JSON.stringify(args.model)}`
		},
		{
			id: 'claude-desktop',
			title: 'Claude Desktop',
			description: tr('llmOps.clientSetup.recipes.claudeDesktopDescription'),
			icon: 'claude',
			steps: [
				<Fragment key="developer-mode">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.claudeDesktopStepDeveloperMode', {
							help: slotToken('help'),
							troubleshooting: slotToken('troubleshooting'),
							enableDeveloperMode: slotToken('enableDeveloperMode')
						}),
						{
							help: <strong>Help</strong>,
							troubleshooting: <strong>Troubleshooting</strong>,
							enableDeveloperMode: <strong>Enable Developer Mode</strong>
						}
					)}
				</Fragment>,
				<Fragment key="relaunch">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.claudeDesktopStepRelaunch', {
							developer: slotToken('developer')
						}),
						{ developer: <strong>Developer</strong> }
					)}
				</Fragment>,
				<Fragment key="configure-gateway">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.claudeDesktopStepConfigureGateway', {
							developer: slotToken('developer'),
							configureInference: slotToken('configureInference'),
							gateway: slotToken('gateway')
						}),
						{
							developer: <strong>Developer</strong>,
							configureInference: <strong>Configure Third-Party Inference</strong>,
							gateway: <strong>Gateway</strong>
						}
					)}
				</Fragment>,
				<Fragment key="enter-key">
					{tr('llmOps.clientSetup.recipes.claudeDesktopStepEnterKey')}
				</Fragment>
			],
			language: 'text',
			code: `Gateway URL: ${base}
API Key: ${requiredApiKey}`
		},
		{
			id: 'codex',
			title: 'Codex CLI',
			description: tr('llmOps.clientSetup.recipes.codexDescription'),
			icon: 'codex',
			language: 'bash',
			code: `export OPENAI_API_KEY=${JSON.stringify(requiredApiKey)}
# If Codex has an existing login it can impact functionality. Better if it's logged out.
# If you don't want to override your Codex configuration, you can set up a new dedicated configuration file.
export CODEX_HOME=/tmp/codex-gateway-home && mkdir -p $CODEX_HOME # optional
codex login --with-api-key <<<"$OPENAI_API_KEY"

codex --model "${args.model}" \\
  -c 'model_provider="gateway"' \\
  -c 'model_providers.gateway.name="Local gateway"' \\
  -c 'model_providers.gateway.base_url="${v1}"'`
		},
		{
			id: 'opencode',
			title: 'OpenCode',
			description: tr('llmOps.clientSetup.recipes.opencodeDescription'),
			icon: 'opencode',
			steps: [
				<Fragment key="create-config">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.opencodeStepCreateConfig', {
							file: slotToken('file')
						}),
						{ file: <code>opencode.json</code> }
					)}
				</Fragment>,
				<Fragment key="run">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.opencodeStepRun', {
							command: slotToken('command')
						}),
						{ command: <code>opencode</code> }
					)}
				</Fragment>
			],
			language: 'bash',
			code: `
cat > opencode.json <<'EOF'
{
  "$schema": "https://opencode.ai/config.json",
  "model": "agentgateway/${args.model}",
  "provider": {
    "agentgateway": {
      "npm": "@ai-sdk/openai-compatible",
      "name": "Agentgateway",
      "options": {
        "baseURL": "${v1}"${openCodeApiKey}
      },
      "models": {
        "${args.model}": {
          "name": "${args.model}"
        }
      }
    }
  }
}
EOF
${openCodeApiKeyExport}
opencode`
		},
		{
			id: 'pi',
			title: 'Pi',
			description: tr('llmOps.clientSetup.recipes.piDescription'),
			icon: 'pi',
			steps: [
				<Fragment key="add-config">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.piStepAddConfig', {
							file: slotToken('file'),
							entry: slotToken('entry'),
							providers: slotToken('providers')
						}),
						{
							file: <code>~/.pi/agent/models.json</code>,
							entry: <code>agentgateway</code>,
							providers: <code>providers</code>
						}
					)}
				</Fragment>,
				<Fragment key="select-model">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.piStepSelectModel', {
							command: slotToken('command'),
							modelCommand: slotToken('modelCommand'),
							model: slotToken('model'),
							provider: slotToken('provider')
						}),
						{
							command: <code>pi</code>,
							modelCommand: <code>/model</code>,
							model: <code>{args.model}</code>,
							provider: <code>agentgateway</code>
						}
					)}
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
			description: tr('llmOps.clientSetup.recipes.gooseDescription'),
			icon: 'goose',
			steps: [
				<Fragment key="configure">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.gooseStepConfigure', {
							command: slotToken('command'),
							configureProviders: slotToken('configureProviders'),
							openai: slotToken('openai')
						}),
						{
							command: <code>goose configure</code>,
							configureProviders: <strong>Configure Providers</strong>,
							openai: <strong>OpenAI</strong>
						}
					)}
				</Fragment>,
				<Fragment key="persist">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.gooseStepPersist', {
							file: slotToken('file')
						}),
						{ file: <code>~/.config/goose/config.yaml</code> }
					)}
				</Fragment>,
				<Fragment key="custom-model">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.gooseStepCustomModel', {
							command: slotToken('command'),
							envVar: slotToken('envVar'),
							file: slotToken('file')
						}),
						{
							command: <code>goose configure</code>,
							envVar: <code>GOOSE_MODEL</code>,
							file: <code>config.yaml</code>
						}
					)}
				</Fragment>
			],
			language: 'bash',
			code: `export GOOSE_PROVIDER=openai
export GOOSE_MODEL=${JSON.stringify(args.model)}
export OPENAI_HOST=${JSON.stringify(base)}
export OPENAI_BASE_PATH=v1/chat/completions
# Goose requires a non-empty key; the gateway holds the real provider credentials.
export OPENAI_API_KEY=${JSON.stringify(requiredApiKey)}

goose session`
		},
		{
			id: 'cursor',
			title: 'Cursor',
			description: tr('llmOps.clientSetup.recipes.cursorDescription'),
			icon: 'cursor',
			steps: [
				<Fragment key="open-settings">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.cursorStepOpenSettings', {
							settings: slotToken('settings'),
							models: slotToken('models')
						}),
						{
							settings: <strong>Cursor Settings</strong>,
							models: <strong>Models</strong>
						}
					)}
				</Fragment>,
				<Fragment key="override-url">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.cursorStepOverrideUrl', {
							overrideSetting: slotToken('overrideSetting'),
							baseUrl: slotToken('baseUrl')
						}),
						{
							overrideSetting: <strong>Override OpenAI Base URL</strong>,
							baseUrl: <code>{base}</code>
						}
					)}
				</Fragment>,
				<Fragment key="add-model">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.cursorStepAddModel', {
							model: slotToken('model'),
							ask: slotToken('ask'),
							plan: slotToken('plan')
						}),
						{
							model: <code>{args.model}</code>,
							ask: <strong>Ask</strong>,
							plan: <strong>Plan</strong>
						}
					)}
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
			description: tr('llmOps.clientSetup.recipes.githubCopilotDescription'),
			icon: 'copilot',
			steps: [
				<Fragment key="open-settings">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.githubCopilotStepOpenSettings', {
							settings: slotToken('settings'),
							query: slotToken('query')
						}),
						{
							settings: <strong>VS Code Settings</strong>,
							query: <code>github.copilot</code>
						}
					)}
				</Fragment>,
				<Fragment key="set-proxy">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.githubCopilotStepSetProxy', {
							file: slotToken('file')
						}),
						{ file: <code>settings.json</code> }
					)}
				</Fragment>,
				<Fragment key="reload">{tr('llmOps.clientSetup.recipes.githubCopilotStepReload')}</Fragment>
			],
			language: 'json',
			code: `{
  "github.copilot.advanced": {
    "debug.overrideProxyUrl": "${v1}"
  }
}`
		},
		{
			id: 'continue',
			title: 'Continue',
			description: tr('llmOps.clientSetup.recipes.continueDescription'),
			icon: 'continue',
			steps: [
				<Fragment key="add-config">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.continueStepAddConfig', {
							file: slotToken('file'),
							models: slotToken('models')
						}),
						{
							file: <code>~/.continue/config.yaml</code>,
							models: <code>models</code>
						}
					)}
				</Fragment>,
				<Fragment key="select-model">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.continueStepSelectModel', {
							model: slotToken('model')
						}),
						{ model: <strong>agentgateway</strong> }
					)}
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
			description: tr('llmOps.clientSetup.recipes.devinDesktopDescription'),
			icon: 'windsurf',
			steps: [
				<Fragment key="open-settings">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.devinDesktopStepOpenSettings', {
							command: slotToken('command')
						}),
						{ command: <strong>Preferences: Open User Settings (JSON)</strong> }
					)}
				</Fragment>,
				<Fragment key="select-claude-agent">
					{renderSlots(
						tr('llmOps.clientSetup.recipes.devinDesktopStepSelectAgent', {
							agent: slotToken('agent')
						}),
						{ agent: <strong>Claude Agent</strong> }
					)}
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
			description: tr('llmOps.clientSetup.recipes.openaiJsDescription'),
			icon: 'codex',
			provider: 'openai',
			language: 'ts',
			code: `import OpenAI from "openai";

const client = new OpenAI({
  apiKey: "${requiredApiKey}",
  baseURL: "${v1}",
});

const response = await client.chat.completions.create({
  model: "${args.model}",
  messages: [{ role: "user", content: "Hello from agentgateway" }],
});

console.log(response.choices[0]?.message?.content);`
		},
		{
			id: 'openai-python',
			title: 'OpenAI Python SDK',
			description: tr('llmOps.clientSetup.recipes.openaiPythonDescription'),
			icon: 'codex',
			provider: 'openai',
			language: 'python',
			code: `from openai import OpenAI

client = OpenAI(
    api_key="${requiredApiKey}",
    base_url="${v1}",
)

response = client.chat.completions.create(
    model="${args.model}",
    messages=[{"role": "user", "content": "Hello from agentgateway"}],
)

print(response.choices[0].message.content)`
		}
	];
}

function ClientSetupIcon(props: { recipe: ClientRecipe; compact?: boolean }) {
	const className = props.compact ? 'client-svg-icon compact' : 'client-svg-icon';
	if (props.recipe.provider) {
		return (
			<span className={className}>
				<ProviderIcon provider={props.recipe.provider} />
			</span>
		);
	}
	if (props.recipe.icon === 'codex') {
		return (
			<span className={className}>
				<img src={codexIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'claude') {
		return (
			<span className={className}>
				<img src={claudeIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'curl') {
		return (
			<span className={className}>
				<img src={curlIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'cursor') {
		return (
			<span className={className}>
				<img src={cursorIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'copilot') {
		return (
			<span className={className}>
				<img src={githubCopilotIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'continue') {
		return (
			<span className={className}>
				<img src={continueIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'goose') {
		return (
			<span className={className}>
				<img src={gooseIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'opencode') {
		return (
			<span className={className}>
				<img src={opencodeIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'pi') {
		return (
			<span className={className}>
				<img src={piIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	if (props.recipe.icon === 'windsurf') {
		return (
			<span className={className}>
				<img src={windsurfIcon} alt="" aria-hidden="true" />
			</span>
		);
	}
	return (
		<span className={className}>
			<Terminal size={20} />
		</span>
	);
}

function HighlightedCode(props: { code: string; language: string }) {
	return (
		<pre className={`client-code-block code-lang-${props.language}`}>
			<code>{highlightCode(props.code, props.language)}</code>
		</pre>
	);
}

function highlightCode(code: string, language: string) {
	const lines = code.split('\n');
	const keys = contentKeys(lines);
	return lines.flatMap((line, lineIndex) => [
		<span className="code-line" key={keys[lineIndex]}>
			{highlightLine(line, language, lineIndex)}
		</span>,
		lineIndex < lines.length - 1 ? '\n' : null
	]);
}

function highlightLine(line: string, language: string, lineIndex: number): ReactNode {
	if (language === 'bash') return highlightWithRules(line, lineIndex, bashRules);
	if (language === 'json') return highlightWithRules(line, lineIndex, jsonRules);
	if (language === 'python') return highlightWithRules(line, lineIndex, pythonRules);
	if (language === 'text') return highlightWithRules(line, lineIndex, textRules);
	return highlightWithRules(line, lineIndex, tsRules);
}

type CodeRule = {
	className: string;
	pattern: RegExp;
};

const tsRules: CodeRule[] = [
	{ className: 'code-comment', pattern: /\/\/.*/y },
	{
		className: 'code-string',
		pattern: /"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`/y
	},
	{
		className: 'code-keyword',
		pattern: /\b(?:await|const|from|import|new)\b/y
	},
	{ className: 'code-number', pattern: /\b\d+(?:\.\d+)?\b/y },
	{
		className: 'code-property',
		pattern: /\b(?:apiKey|baseURL|client|content|messages|model|response|role)\b(?=\s*:|\.)/y
	},
	{ className: 'code-function', pattern: /\b[A-Za-z_][\w]*(?=\()/y }
];

const pythonRules: CodeRule[] = [
	{ className: 'code-comment', pattern: /#.*/y },
	{ className: 'code-string', pattern: /"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/y },
	{
		className: 'code-keyword',
		pattern: /\b(?:from|import|client|response)\b/y
	},
	{ className: 'code-number', pattern: /\b\d+(?:\.\d+)?\b/y },
	{
		className: 'code-property',
		pattern: /\b(?:api_key|base_url|messages|model)\b(?=\s*=)/y
	},
	{ className: 'code-function', pattern: /\b[A-Za-z_][\w]*(?=\()/y }
];

const bashRules: CodeRule[] = [
	{ className: 'code-comment', pattern: /#.*/y },
	{ className: 'code-string', pattern: /"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'/y },
	{
		className: 'code-keyword',
		pattern: /\b(?:curl|export|claude|codex|goose)\b/y
	},
	{ className: 'code-flag', pattern: /--?[A-Za-z][\w-]*/y },
	{ className: 'code-number', pattern: /\b\d+(?:\.\d+)?\b/y }
];

const jsonRules: CodeRule[] = [
	{ className: 'code-string', pattern: /"(?:\\.|[^"\\])*"/y },
	{ className: 'code-keyword', pattern: /\b(?:true|false|null)\b/y },
	{ className: 'code-number', pattern: /-?\b\d+(?:\.\d+)?\b/y }
];

const textRules: CodeRule[] = [
	{ className: 'code-property', pattern: /^[^:]+(?=:)/y },
	{ className: 'code-string', pattern: /https?:\/\/\S+/y },
	{ className: 'code-string', pattern: /\bagw_sk_[A-Za-z0-9_.-]*/y }
];

function highlightWithRules(line: string, lineIndex: number, rules: CodeRule[]) {
	const nodes: ReactNode[] = [];
	let position = 0;
	while (position < line.length) {
		const match = matchRule(line, position, rules);
		if (!match) {
			nodes.push(line[position]);
			position += 1;
			continue;
		}
		nodes.push(
			<span className={match.rule.className} key={`${lineIndex}-${position}`}>
				{match.text}
			</span>
		);
		position += match.text.length;
	}
	return nodes;
}

function matchRule(line: string, position: number, rules: CodeRule[]) {
	for (const rule of rules) {
		rule.pattern.lastIndex = position;
		const match = rule.pattern.exec(line);
		if (match?.index === position && match[0]) {
			return { rule, text: match[0] };
		}
	}
	return null;
}

function slotToken(name: string) {
	return `\uE000${name}\uE001`;
}

function renderSlots(text: string, slots: Record<string, ReactNode>): ReactNode {
	const parts = text.split(/(\uE000[^\uE001]+\uE001)/);
	const keys = contentKeys(parts);
	return parts.map((part, index) => {
		if (part.startsWith('\uE000') && part.endsWith('\uE001')) {
			const name = part.slice(1, -1);
			return <Fragment key={keys[index]}>{slots[name]}</Fragment>;
		}
		return part ? <Fragment key={keys[index]}>{part}</Fragment> : null;
	});
}
