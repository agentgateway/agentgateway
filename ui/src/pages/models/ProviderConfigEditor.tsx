import { Button, Input } from 'antd';
import { Eye, EyeOff } from 'lucide-react';
import { useEffect, useState } from 'react';

import { CloudRegionCombobox } from '@/components/CloudRegionCombobox';
import { UnsupportedInForm } from '@/components/EditorContracts';
import { EnumSelector } from '@/components/EnumSelector';
import { Dropdown, Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { ProviderIcon } from '@/components/ProviderIcon';
import {
	providerDisplayName,
	providerLabel,
	providerReferenceName,
	visibleProviderNames
} from '@/config';
import { tr } from '@/i18n';
import { CustomFormats } from '@/pages/models/CustomFormats';
import { cleanEmpty, isRecord } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';
import type {
	CanonicalProviderAuth,
	CustomProvider,
	LlmModel,
	LlmParams,
	LlmProvider,
	ModelProvider,
	ProviderAuth,
	ProviderName,
	SecretFromFile
} from '@/types';

export function ProviderConfigEditor(props: {
	provider: ModelProvider | null;
	params?: LlmParams;
	auth?: ProviderAuth | null;
	providers?: LlmProvider[];
	help: SchemaHelp;
	apiKeyError?: string | null;
	onProviderChange: (provider: ModelProvider, params: LlmParams) => void;
	onParamsChange: (params: LlmParams) => void;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
	const providerReference = providerReferenceName(props.provider);
	const provider = providerLabel(props.provider) as ProviderName;
	const providerChoices = visibleProviderNames(true);
	const selectedProviderValue = providerReference
		? `provider:${providerReference}`
		: provider
			? `builtin:${provider}`
			: '';
	const azureResourceType = props.params?.azureResourceType ?? 'openAI';
	const options = [
		...(props.providers ?? []).map(item => {
			const itemProvider = providerLabel(item.provider) as ProviderName;
			const displayName = providerDisplayName(itemProvider);
			return {
				value: `provider:${item.name}`,
				label: (
					<>
						{item.name} <small className="muted">{tr('models.provider.configured')}</small>
					</>
				),
				icon: <ProviderIcon provider={itemProvider} />,
				searchText: `${item.name} ${displayName}`
			};
		}),
		...providerChoices.map(name => ({
			value: `builtin:${name}`,
			label: providerDisplayName(name),
			icon: <ProviderIcon provider={name} />,
			searchText: providerDisplayName(name)
		}))
	];

	function patchParams(value: Partial<LlmParams>) {
		props.onParamsChange({ ...(props.params ?? {}), ...value });
	}

	function setProvider(nextProvider: ProviderName) {
		props.onAuthChange?.(null);
		props.onProviderChange(
			nextProvider === 'custom' ? { custom: { formats: [{ type: 'completions' }] } } : nextProvider,
			{
				...(props.params ?? {}),
				apiKey: null,
				...(nextProvider === 'azure' ? { azureResourceType: 'openAI' } : {})
			}
		);
	}

	useEffect(() => {
		if (provider === 'azure' && !props.params?.azureResourceType) {
			props.onParamsChange({ ...(props.params ?? {}), azureResourceType: 'openAI' });
		}
	}, [props.onParamsChange, props.params, provider]);

	function setProviderChoice(value: string) {
		if (value.startsWith('provider:')) {
			const reference = value.slice('provider:'.length);
			props.onAuthChange?.(null);
			props.onProviderChange(
				{ reference },
				props.params?.model ? { model: props.params.model } : {}
			);
			return;
		}
		setProvider(value.replace(/^builtin:/, '') as ProviderName);
	}

	return (
		<>
			<FieldGroup
				label={tr('models.table.provider')}
				path="provider"
				tooltip={props.help.field<LlmModel>('LocalLLMModels', 'provider')}
			>
				<Dropdown
					ariaLabel={tr('models.table.provider')}
					value={selectedProviderValue}
					searchable
					options={options}
					placeholder={tr('models.provider.selectProvider')}
					allowEmpty
					onChange={setProviderChoice}
				/>
			</FieldGroup>

			{props.provider && !providerReference ? (
				<>
					{provider === 'bedrock' ? (
						<AwsCredentials value={props.auth} onChange={props.onAuthChange} />
					) : provider === 'vertex' ? (
						<GcpCredentials value={props.auth} onChange={props.onAuthChange} />
					) : provider === 'azure' ? (
						<AzureCredentials
							auth={props.auth}
							apiKey={props.params?.apiKey}
							onAuthChange={props.onAuthChange}
							onApiKeyChange={apiKey => patchParams({ apiKey })}
						/>
					) : (
						<FieldGroup
							label={tr('models.provider.apiKey')}
							tooltip={props.help.field<LlmParams>('LocalLLMParams', 'apiKey')}
							className={props.apiKeyError ? 'invalid' : undefined}
							hint={props.apiKeyError ?? undefined}
						>
							<ApiKeyInput
								value={props.params?.apiKey}
								onChange={apiKey => patchParams({ apiKey })}
							/>
						</FieldGroup>
					)}

					{provider === 'vertex' ? (
						<div className="form-grid">
							<Field
								label={tr('models.provider.vertexProject')}
								tooltip={props.help.field<LlmParams>(
									'LocalLLMParams',
									'vertexProject',
									tr('models.provider.vertexProjectTooltip')
								)}
							>
								<Input
									value={props.params?.vertexProject ?? ''}
									onChange={event => patchParams({ vertexProject: event.target.value || null })}
								/>
							</Field>
							<Field
								label={tr('models.provider.vertexRegion')}
								tooltip={props.help.field<LlmParams>(
									'LocalLLMParams',
									'vertexRegion',
									tr('models.provider.vertexRegionTooltip')
								)}
								hint={tr('models.provider.vertexRegionHint')}
							>
								<CloudRegionCombobox
									cloud="google"
									ariaLabel={tr('models.provider.vertexRegion')}
									value={props.params?.vertexRegion ?? ''}
									onChange={value => patchParams({ vertexRegion: value || null })}
									placeholder="us-central1"
								/>
							</Field>
						</div>
					) : null}
					{provider === 'bedrock' ? (
						<Field
							label={tr('models.provider.awsRegion')}
							tooltip={props.help.field<LlmParams>(
								'LocalLLMParams',
								'awsRegion',
								tr('models.provider.awsRegionTooltip')
							)}
						>
							<CloudRegionCombobox
								cloud="aws"
								ariaLabel={tr('models.provider.awsRegion')}
								value={props.params?.awsRegion ?? ''}
								onChange={value => patchParams({ awsRegion: value || null })}
								placeholder="us-west-2"
							/>
						</Field>
					) : null}
					{provider === 'bedrock' ? (
						<FieldGroup
							label={tr('models.provider.bedrockEndpoint')}
							tooltip={tr('models.provider.bedrockEndpointTooltip')}
						>
							<EnumSelector<NonNullable<LlmParams['bedrockEndpointPreference']>>
								ariaLabel={tr('models.provider.bedrockEndpoint')}
								value={props.params?.bedrockEndpointPreference ?? 'runtimePreferred'}
								onChange={bedrockEndpointPreference => patchParams({ bedrockEndpointPreference })}
								options={[
									{ value: 'runtimePreferred', label: tr('models.provider.bedrockPreferRuntime') },
									{ value: 'mantlePreferred', label: tr('models.provider.bedrockPreferMantle') },
									{ value: 'mantleOnly', label: tr('models.provider.bedrockMantleOnly') },
									{ value: 'runtimeOnly', label: tr('models.provider.bedrockRuntimeOnly') }
								]}
								schema={props.help.fieldNode<LlmParams>(
									'LocalLLMParams',
									'bedrockEndpointPreference'
								)}
							/>
						</FieldGroup>
					) : null}
					{provider === 'ollama' ? (
						<Field
							label={tr('models.provider.baseUrl')}
							tooltip={props.help.field<LlmParams>(
								'LocalLLMParams',
								'baseUrl',
								tr('models.provider.ollamaBaseUrlTooltip')
							)}
							hint={tr('models.provider.ollamaBaseUrlHint')}
						>
							<Input
								value={props.params?.baseUrl ?? ''}
								onChange={event => patchParams({ baseUrl: event.target.value || null })}
								placeholder="http://localhost:11434/v1"
							/>
						</Field>
					) : null}
					{provider === 'azure' ? (
						<div className="form-grid">
							<Field
								label={tr('models.provider.azureResourceName')}
								tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureResourceName')}
							>
								<Input
									value={props.params?.azureResourceName ?? ''}
									onChange={event =>
										patchParams({
											azureResourceName: event.target.value || null
										})
									}
								/>
							</Field>
							<Field
								label={tr('models.provider.azureApiVersion')}
								tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureApiVersion')}
								hint={tr('models.provider.azureApiVersionHint')}
							>
								<Input
									value={props.params?.azureApiVersion ?? ''}
									onChange={event => patchParams({ azureApiVersion: event.target.value || null })}
								/>
							</Field>
							<FieldGroup
								label={tr('models.provider.azureResourceType')}
								tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureResourceType')}
							>
								<EnumSelector
									ariaLabel={tr('models.provider.azureResourceType')}
									value={azureResourceType}
									options={[
										{ value: 'openAI', label: 'OpenAI' },
										{ value: 'foundry', label: 'Foundry' }
									]}
									schema={props.help.node([
										'$defs',
										'LocalLLMParams',
										'properties',
										'azureResourceType'
									])}
									onChange={value => patchParams({ azureResourceType: value })}
								/>
							</FieldGroup>
							{azureResourceType === 'foundry' ? (
								<Field
									label={tr('models.provider.azureProjectName')}
									tooltip={props.help.field<LlmParams>('LocalLLMParams', 'azureProjectName')}
								>
									<Input
										value={props.params?.azureProjectName ?? ''}
										onChange={event =>
											patchParams({
												azureProjectName: event.target.value || null
											})
										}
									/>
								</Field>
							) : null}
						</div>
					) : null}
					{provider === 'custom' &&
					props.provider &&
					typeof props.provider !== 'string' &&
					'custom' in props.provider ? (
						<CustomProviderSettings
							provider={props.provider}
							params={props.params}
							help={props.help}
							onProviderChange={nextProvider =>
								props.onProviderChange(nextProvider, props.params ?? {})
							}
							onParamsChange={props.onParamsChange}
						/>
					) : null}
				</>
			) : null}
		</>
	);
}

function CustomProviderSettings(props: {
	provider: Extract<ModelProvider, { custom: unknown }>;
	params?: LlmParams;
	help: SchemaHelp;
	onProviderChange: (provider: ModelProvider) => void;
	onParamsChange: (params: LlmParams) => void;
}) {
	const fakeModel: LlmModel = {
		name: '',
		provider: props.provider,
		params: props.params
	};

	return (
		<section className="policy-form-section">
			<div className="policy-form-section-header">
				<span className="policy-form-section-icon">
					<ProviderIcon provider="custom" />
				</span>
				<div>
					<h4>{tr('models.provider.customTitle')}</h4>
					<p>{tr('models.provider.customDescription')}</p>
				</div>
			</div>
			<div className="policy-form-section-body">
				<Field
					label={tr('models.provider.baseUrl')}
					tooltip={props.help.field<LlmParams>('LocalLLMParams', 'baseUrl')}
				>
					<Input
						value={props.params?.baseUrl ?? ''}
						onChange={event =>
							props.onParamsChange({
								...(props.params ?? {}),
								baseUrl: event.target.value || null
							})
						}
						placeholder="https://llm.internal.example.com"
					/>
				</Field>
				<div className="section-heading compact">
					<h3>{tr('models.provider.routeFormats')}</h3>
					<p>
						{props.help.field<CustomProvider>(
							'CustomProvider',
							'formats',
							tr('models.provider.routeFormatsDescription')
						)}
					</p>
				</div>
				<CustomFormats
					model={fakeModel}
					help={props.help}
					setModel={value => {
						const next = typeof value === 'function' ? value(fakeModel) : value;
						props.onProviderChange(next.provider);
					}}
				/>
			</div>
		</section>
	);
}

type AwsCredentialMode = 'ambient' | 'static';
type GcpCredentialMode = 'ambient' | 'file';
type AzureCredentialMode = 'default' | 'managedIdentity' | 'apiKey';

type ProviderAuthKey = 'aws' | 'gcp' | 'azure';
type ProviderAuthVariant<K extends ProviderAuthKey> = Extract<
	CanonicalProviderAuth,
	Record<K, unknown>
>;

function canonicalAuth<K extends ProviderAuthKey>(
	auth: ProviderAuth | null | undefined,
	key: K
): ProviderAuthVariant<K> | null {
	return typeof auth === 'object' && auth !== null && key in auth
		? (auth as ProviderAuthVariant<K>)
		: null;
}

function AwsCredentials(props: {
	value?: ProviderAuth | null;
	onChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
	const aws = canonicalAuth(props.value, 'aws')?.aws ?? null;
	const staticAws = aws && 'accessKeyId' in aws ? aws : null;
	const [mode, setMode] = useState<AwsCredentialMode>(staticAws ? 'static' : 'ambient');
	const [accessKeyId, setAccessKeyId] = useState(staticAws?.accessKeyId ?? '');
	const [secretAccessKey, setSecretAccessKey] = useState(staticAws?.secretAccessKey ?? '');
	const [sessionToken, setSessionToken] = useState(staticAws?.sessionToken ?? '');
	const [showSecret, setShowSecret] = useState(false);

	function setAmbient() {
		setMode('ambient');
		// Ambient credentials keep the region, service, and assumed role.
		const implicit = aws
			? cleanEmpty({
					region: aws.region,
					serviceName: aws.serviceName,
					assumeRole: 'assumeRole' in aws ? aws.assumeRole : undefined
				})
			: undefined;
		props.onChange?.(
			isRecord(implicit) && Object.keys(implicit).length
				? ({ aws: implicit } as CanonicalProviderAuth)
				: null
		);
	}

	function saveStatic(next: {
		accessKeyId?: string;
		secretAccessKey?: string;
		sessionToken?: string | null;
	}) {
		const merged = {
			accessKeyId,
			secretAccessKey,
			sessionToken: sessionToken || null,
			...next
		};
		setAccessKeyId(merged.accessKeyId ?? '');
		setSecretAccessKey(merged.secretAccessKey ?? '');
		setSessionToken(merged.sessionToken ?? '');
		props.onChange?.({
			aws: {
				accessKeyId: merged.accessKeyId ?? '',
				secretAccessKey: merged.secretAccessKey ?? '',
				region: aws?.region ?? null,
				sessionToken: merged.sessionToken || null,
				serviceName: aws?.serviceName ?? null
			}
		});
	}

	return (
		<FieldGroup label={tr('models.credentials.aws')} tooltip={tr('models.credentials.awsTooltip')}>
			<div className="credential-row">
				<SegmentedControl<AwsCredentialMode>
					ariaLabel={tr('models.credentials.aws')}
					value={mode}
					options={[
						{ value: 'ambient', label: tr('models.credentials.ambient') },
						{ value: 'static', label: tr('models.credentials.static') }
					]}
					onChange={next => {
						if (next === 'ambient') {
							setAmbient();
							return;
						}
						setMode('static');
						saveStatic({});
					}}
				/>
				{mode === 'static' ? (
					<div className="credential-grid">
						<Input
							value={accessKeyId}
							onChange={event => saveStatic({ accessKeyId: event.target.value })}
							placeholder={tr('models.credentials.awsAccessKeyIdPlaceholder')}
						/>
						<Input
							value={secretAccessKey}
							type="text"
							className={showSecret ? undefined : 'masked-secret-input'}
							onChange={event => saveStatic({ secretAccessKey: event.target.value })}
							placeholder={tr('models.credentials.awsSecretAccessKeyPlaceholder')}
							autoComplete="off"
							autoCorrect="off"
							autoCapitalize="none"
							data-1p-ignore="true"
							data-lpignore="true"
							data-form-type="other"
							name="agw-aws-secret-access-key"
							suffix={
								<VisibilityButton
									visible={showSecret}
									onClick={() => setShowSecret(current => !current)}
								/>
							}
						/>
						<Input
							value={sessionToken}
							onChange={event => saveStatic({ sessionToken: event.target.value || null })}
							placeholder={tr('models.credentials.sessionTokenPlaceholder')}
						/>
					</div>
				) : null}
			</div>
		</FieldGroup>
	);
}

function GcpCredentials(props: {
	value?: ProviderAuth | null;
	onChange?: (auth: CanonicalProviderAuth | null) => void;
}) {
	const gcp = canonicalAuth(props.value, 'gcp')?.gcp ?? null;
	const file =
		gcp &&
		'credential' in gcp &&
		typeof gcp.credential === 'object' &&
		gcp.credential &&
		'file' in gcp.credential
			? gcp.credential.file
			: '';
	const [mode, setMode] = useState<GcpCredentialMode>(file ? 'file' : 'ambient');
	if (gcp?.credential && !file) {
		return <UnsupportedInForm supports={tr('models.credentials.unsupportedGcp')} />;
	}

	// Keeps the token type and audience, which the form does not show.
	function setCredential(credential: { file: string } | null) {
		const next = cleanEmpty({ ...gcp, credential });
		props.onChange?.(
			isRecord(next) && Object.keys(next).length ? ({ gcp: next } as CanonicalProviderAuth) : null
		);
	}

	function setFile(path: string) {
		setCredential(path.trim() ? { file: path } : null);
	}

	return (
		<FieldGroup
			label={tr('models.credentials.google')}
			tooltip={tr('models.credentials.googleTooltip')}
		>
			<div className="credential-row">
				<SegmentedControl<GcpCredentialMode>
					ariaLabel={tr('models.credentials.google')}
					value={mode}
					options={[
						{ value: 'ambient', label: 'ADC' },
						{ value: 'file', label: tr('models.source.file') }
					]}
					onChange={next => {
						setMode(next);
						if (next === 'ambient') setCredential(null);
						else setFile(file);
					}}
				/>
				{mode === 'file' ? (
					<Input
						value={file}
						onChange={event => setFile(event.target.value)}
						placeholder="$HOME/.secrets/gcp-sa.json"
					/>
				) : null}
			</div>
		</FieldGroup>
	);
}

function AzureCredentials(props: {
	auth?: ProviderAuth | null;
	apiKey?: SecretFromFile | string | null;
	onAuthChange?: (auth: CanonicalProviderAuth | null) => void;
	onApiKeyChange: (apiKey: SecretFromFile | string | null) => void;
}) {
	const azure = canonicalAuth(props.auth, 'azure')?.azure ?? null;
	const managed =
		azure &&
		'explicitConfig' in azure &&
		typeof azure.explicitConfig === 'object' &&
		azure.explicitConfig !== null &&
		'managedIdentity' in azure.explicitConfig
			? azure.explicitConfig.managedIdentity
			: null;
	const [mode, setMode] = useState<AzureCredentialMode>(
		props.apiKey ? 'apiKey' : managed ? 'managedIdentity' : 'default'
	);
	const [clientId, setClientId] = useState(azureManagedIdentityClientId(managed));
	if (azure && ('developerImplicit' in azure || ('explicitConfig' in azure && !managed))) {
		return <UnsupportedInForm supports={tr('models.credentials.unsupportedAzure')} />;
	}

	function setDefault() {
		setMode('default');
		props.onApiKeyChange(null);
		props.onAuthChange?.(null);
	}

	function setManaged(nextClientId = clientId) {
		setMode('managedIdentity');
		setClientId(nextClientId);
		props.onApiKeyChange(null);
		props.onAuthChange?.({
			azure: {
				explicitConfig: {
					managedIdentity: {
						userAssignedIdentity: nextClientId.trim() ? { clientId: nextClientId.trim() } : null
					}
				}
			}
		});
	}

	function setApiKeyMode() {
		setMode('apiKey');
		props.onAuthChange?.(null);
	}

	return (
		<FieldGroup
			label={tr('models.credentials.azure')}
			tooltip={tr('models.credentials.azureTooltip')}
		>
			<div className="credential-row">
				<SegmentedControl<AzureCredentialMode>
					ariaLabel={tr('models.credentials.azure')}
					value={mode}
					options={[
						{ value: 'default', label: tr('models.credentials.default') },
						{ value: 'managedIdentity', label: tr('models.credentials.managed') },
						{ value: 'apiKey', label: tr('models.credentials.apiKey') }
					]}
					onChange={next =>
						next === 'default' ? setDefault() : next === 'apiKey' ? setApiKeyMode() : setManaged()
					}
				/>
				{mode === 'managedIdentity' ? (
					<Input
						value={clientId}
						onChange={event => setManaged(event.target.value)}
						placeholder={tr('models.credentials.clientIdPlaceholder')}
					/>
				) : mode === 'apiKey' ? (
					<ApiKeyInput value={props.apiKey} onChange={props.onApiKeyChange} />
				) : null}
			</div>
		</FieldGroup>
	);
}

type ApiKeyMode = 'unset' | 'env' | 'key' | 'file';

function ApiKeyInput(props: {
	value: string | SecretFromFile | null | undefined;
	onChange: (value: string | SecretFromFile | null) => void;
}) {
	const [mode, setMode] = useState<ApiKeyMode>(() => apiKeyMode(props.value));
	const [showKey, setShowKey] = useState(false);

	useEffect(() => {
		setMode(apiKeyMode(props.value));
	}, [props.value]);

	const inputValue = apiKeyInputValue(props.value, mode);

	function setNextMode(nextMode: ApiKeyMode) {
		setMode(nextMode);
		setShowKey(false);
		if (nextMode === 'unset') {
			props.onChange(null);
			return;
		}
		props.onChange(apiKeyFromInput(inputValue, nextMode));
	}

	return (
		<div className="api-key-input-row">
			<SegmentedControl<ApiKeyMode>
				ariaLabel={tr('models.credentials.apiKeySource')}
				value={mode}
				options={[
					{ value: 'unset', label: tr('models.credentials.unset') },
					{ value: 'env', label: tr('models.credentials.envVar') },
					{ value: 'key', label: tr('models.credentials.apiKey') },
					{ value: 'file', label: tr('models.source.file') }
				]}
				onChange={setNextMode}
			/>
			{mode === 'unset' ? (
				<span className="api-key-unset-copy">{tr('models.credentials.noneConfigured')}</span>
			) : (
				<Input
					value={inputValue}
					type="text"
					className={mode === 'key' && !showKey ? 'masked-secret-input' : undefined}
					autoComplete="off"
					autoCorrect="off"
					autoCapitalize="none"
					data-1p-ignore="true"
					data-lpignore="true"
					data-form-type="other"
					name={`agw-provider-${mode}`}
					spellCheck={false}
					onChange={event => props.onChange(apiKeyFromInput(event.target.value, mode))}
					placeholder={
						mode === 'env' ? 'ENV_VAR_NAME' : mode === 'file' ? '$HOME/.secrets/provider' : 'sk-...'
					}
					suffix={
						mode === 'key' ? (
							<VisibilityButton visible={showKey} onClick={() => setShowKey(current => !current)} />
						) : undefined
					}
				/>
			)}
		</div>
	);
}

function azureManagedIdentityClientId(value: unknown) {
	if (!value || typeof value !== 'object' || !('userAssignedIdentity' in value)) return '';
	const identity = value.userAssignedIdentity;
	if (!identity || typeof identity !== 'object' || !('clientId' in identity)) return '';
	return typeof identity.clientId === 'string' ? identity.clientId : '';
}

function VisibilityButton(props: { visible: boolean; onClick: () => void }) {
	return (
		<Button
			type="text"
			size="small"
			aria-label={
				props.visible ? tr('models.credentials.hideSecret') : tr('models.credentials.showSecret')
			}
			icon={props.visible ? <EyeOff size={16} /> : <Eye size={16} />}
			onClick={props.onClick}
		/>
	);
}

function apiKeyMode(value: string | SecretFromFile | null | undefined): ApiKeyMode {
	if (typeof value === 'object' && value && 'file' in value) return 'file';
	if (typeof value === 'string' && value.startsWith('$')) return 'env';
	if (typeof value === 'string') return 'key';
	return 'unset';
}

function apiKeyInputValue(value: string | SecretFromFile | null | undefined, mode: ApiKeyMode) {
	if (!value) return '';
	if (mode === 'file' && typeof value === 'object' && 'file' in value) return value.file;
	if (mode === 'env' && typeof value === 'string')
		return value.startsWith('$') ? value.slice(1) : value;
	if (mode === 'key' && typeof value === 'string') return value;
	return '';
}

function apiKeyFromInput(value: string, mode: ApiKeyMode): string | SecretFromFile | null {
	const trimmed = value.trim();
	if (mode === 'unset') return null;
	if (mode === 'file') return { file: trimmed };
	if (mode === 'env') return trimmed.startsWith('$') ? trimmed : `$${trimmed}`;
	return value;
}
