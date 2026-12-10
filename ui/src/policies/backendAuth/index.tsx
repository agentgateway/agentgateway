import {
	ArrowLeftRight,
	Bot,
	Cloud,
	CloudCog,
	FileCode2,
	FileSignature,
	KeyRound,
	Server,
	ShieldCheck
} from 'lucide-react';
import { type ReactNode, useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { EnumSelector, type EnumSelectorOption } from '@/components/EnumSelector';
import { FieldGroup, StatusBanner } from '@/components/Primitives';
import { parseSchemaYamlEditorValue, SchemaYamlEditor } from '@/components/SchemaYamlEditor';
import type { BackendAuth } from '@/gateway-config';
import { AwsFields, awsDraftFrom, awsDraftToValue } from '@/policies/backendAuth/aws';
import { AzureFields, azureDraftFrom, azureDraftToValue } from '@/policies/backendAuth/azure';
import { GcpFields, gcpDraftFrom, gcpDraftToValue } from '@/policies/backendAuth/gcp';
import {
	JwtSignFields,
	jwtSignDraftFrom,
	jwtSignDraftToValue
} from '@/policies/backendAuth/jwtSign';
import { KeyFields, keyDraftFrom, keyDraftToValue } from '@/policies/backendAuth/key';
import {
	OAuthTokenExchangeFields,
	oauthTokenExchangeDraftFrom,
	oauthTokenExchangeDraftToValue
} from '@/policies/backendAuth/oauthTokenExchange';
import {
	PassthroughFields,
	passthroughDraftFromValue,
	passthroughDraftToValue
} from '@/policies/backendAuth/passthrough';
import { isRecord, toYamlText } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';

// Each structured method: how to read its draft from the method's value, write
// it back, and edit it.
const methods = {
	passthrough: {
		from: (value: unknown) => passthroughDraftFromValue(isRecord(value) ? value : {}),
		to: (draft: ReturnType<typeof passthroughDraftFromValue>) => ({
			passthrough: passthroughDraftToValue(draft)
		}),
		Fields: PassthroughFields
	},
	key: {
		from: keyDraftFrom,
		to: (draft: ReturnType<typeof keyDraftFrom>) => ({ key: keyDraftToValue(draft) }),
		Fields: KeyFields
	},
	gcp: {
		from: gcpDraftFrom,
		to: (draft: ReturnType<typeof gcpDraftFrom>) => ({ gcp: gcpDraftToValue(draft) }),
		Fields: GcpFields
	},
	aws: {
		from: awsDraftFrom,
		to: (draft: ReturnType<typeof awsDraftFrom>) => ({ aws: awsDraftToValue(draft) }),
		Fields: AwsFields
	},
	azure: {
		from: azureDraftFrom,
		to: (draft: ReturnType<typeof azureDraftFrom>) => ({ azure: azureDraftToValue(draft) }),
		Fields: AzureFields
	},
	jwtSign: {
		from: jwtSignDraftFrom,
		to: (draft: ReturnType<typeof jwtSignDraftFrom>) => ({ jwtSign: jwtSignDraftToValue(draft) }),
		Fields: JwtSignFields
	},
	oauthTokenExchange: {
		from: oauthTokenExchangeDraftFrom,
		to: (draft: ReturnType<typeof oauthTokenExchangeDraftFrom>) => ({
			oauthTokenExchange: oauthTokenExchangeDraftToValue(draft)
		}),
		Fields: OAuthTokenExchangeFields
	},
	copilot: {
		from: () => null,
		to: () => 'copilot',
		Fields: () => null
	}
};

type Method = keyof typeof methods;
type AuthKind = Method | 'raw';
type Drafts = { [M in Method]: ReturnType<(typeof methods)[M]['from']> };

const kindOptions: Array<EnumSelectorOption<AuthKind>> = [
	{
		value: 'passthrough',
		label: 'Passthrough',
		description: 'Forward the validated incoming JWT to the backend.',
		icon: <ShieldCheck size={16} />
	},
	{
		value: 'key',
		label: 'API key',
		description: 'Send a secret, or a value computed from the request.',
		icon: <KeyRound size={16} />
	},
	{
		value: 'gcp',
		label: 'Google Cloud',
		description: 'Fetch a Google Cloud access token or ID token.',
		icon: <Cloud size={16} />
	},
	{
		value: 'aws',
		label: 'AWS',
		description: 'Sign requests with AWS SigV4.',
		icon: <Server size={16} />
	},
	{
		value: 'azure',
		label: 'Azure',
		description: 'Fetch an Azure access token.',
		icon: <CloudCog size={16} />
	},
	{
		value: 'jwtSign',
		label: 'JWT signing',
		description: 'Sign a short-lived JWT with a private key on each request.',
		icon: <FileSignature size={16} />
	},
	{
		value: 'oauthTokenExchange',
		label: 'OAuth token exchange',
		description: 'Exchange the caller token for a backend token at an OAuth server.',
		icon: <ArrowLeftRight size={16} />
	},
	{
		value: 'copilot',
		label: 'GitHub Copilot',
		description: 'Authenticate to GitHub Copilot.',
		icon: <Bot size={16} />
	},
	{
		value: 'raw',
		label: 'Raw YAML',
		description:
			'Edit the policy YAML directly, with schema autocompletion. Use for cross-app access.',
		icon: <FileCode2 size={16} />
	}
];

export function BackendAuthPolicyEditor(props: {
	formId?: string;
	backendAuth: BackendAuth | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (value: BackendAuth) => void;
}) {
	const [kind, setKind] = useState<AuthKind>(() => kindOf(props.backendAuth));
	const [drafts, setDrafts] = useState<Drafts>(() => draftsFrom(props.backendAuth));
	const [yamlText, setYamlText] = useState(() => initialYamlText(props.backendAuth));
	const [error, setError] = useState<string | null>(null);

	// Validates against the canonical BackendAuth schema, which flags the legacy
	// `key: <string|{file}>` shorthand the gateway still accepts.
	const schema = props.help.node(['$defs', 'BackendAuth']);
	const merged = useMergedEdits(
		props.backendAuth,
		kind === 'raw' ? parseOrUndefined(yamlText) : authValue(kind, drafts)
	);

	function save() {
		if (kind !== 'raw') {
			props.onSave(merged.value as BackendAuth);
			return;
		}
		try {
			setError(null);
			const parsed = parseSchemaYamlEditorValue(yamlText);
			if (isEmptyValue(parsed)) {
				setError('Backend auth cannot be empty.');
				return;
			}
			props.onSave(parsed as BackendAuth);
		} catch (err) {
			setError(err instanceof Error ? err.message : 'Invalid YAML');
		}
	}

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			{kind === 'raw' ? null : <LostFieldsWarning lost={merged.lost} />}
			<FieldGroup
				label="Auth method"
				tooltip={props.help.definition(
					'BackendAuth',
					'Select how the gateway authenticates to the backend.'
				)}
			>
				<EnumSelector
					ariaLabel="Auth method"
					value={kind}
					options={kindOptions}
					onChange={next => {
						setKind(next);
						setError(null);
					}}
				/>
			</FieldGroup>

			{kind === 'raw' ? (
				<>
					{error ? (
						<StatusBanner state="bad" title="Invalid YAML">
							{error}
						</StatusBanner>
					) : null}
					<FieldGroup label="Backend auth YAML">
						<SchemaYamlEditor
							path="agentgateway-policy-backend-auth-raw.yaml"
							schema={schema ?? {}}
							showLineNumbers={false}
							invalid={Boolean(error)}
							value={yamlText}
							onChange={value => {
								setYamlText(value);
								if (error) setError(null);
								// The YAML is the whole value, so it replaces the original.
								const parsed = parseOrUndefined(value);
								if (parsed !== undefined) merged.reset(parsed);
							}}
							onSave={save}
						/>
					</FieldGroup>
				</>
			) : (
				<MethodFields
					kind={kind}
					drafts={drafts}
					help={props.help}
					onChange={next => setDrafts(current => ({ ...current, [kind]: next }))}
				/>
			)}
		</form>
	);
}

function MethodFields<M extends Method>(props: {
	kind: M;
	drafts: Drafts;
	help: SchemaHelp;
	onChange: (next: Drafts[M]) => void;
}) {
	const Fields = methods[props.kind].Fields as (props: {
		value: Drafts[M];
		help: SchemaHelp;
		onChange: (next: Drafts[M]) => void;
	}) => ReactNode;
	return <Fields value={props.drafts[props.kind]} help={props.help} onChange={props.onChange} />;
}

// The method a value configures: the string `copilot`, or the object's one key
// besides the shared `credentials`.
function methodOf(value: unknown): string | undefined {
	if (value === 'copilot') return 'copilot';
	if (!isRecord(value)) return undefined;
	return Object.keys(value).find(key => key !== 'credentials');
}

// A new policy opens on passthrough; a method without a form opens as raw YAML.
function kindOf(value: unknown): AuthKind {
	if (value === null || value === undefined) return 'passthrough';
	const method = methodOf(value);
	return method && method in methods ? (method as Method) : 'raw';
}

function draftsFrom(value: unknown): Drafts {
	const method = methodOf(value);
	const own = (name: Method) => (method === name && isRecord(value) ? value[name] : undefined);
	return {
		passthrough: methods.passthrough.from(own('passthrough')),
		key: methods.key.from(own('key')),
		gcp: methods.gcp.from(own('gcp')),
		aws: methods.aws.from(own('aws')),
		azure: methods.azure.from(own('azure')),
		jwtSign: methods.jwtSign.from(own('jwtSign')),
		oauthTokenExchange: methods.oauthTokenExchange.from(own('oauthTokenExchange')),
		copilot: methods.copilot.from()
	};
}

function authValue(kind: Method, drafts: Drafts): unknown {
	const method = methods[kind] as { to: (draft: unknown) => unknown };
	return method.to(drafts[kind]);
}

function isEmptyValue(value: unknown): boolean {
	return !value || (typeof value === 'object' && Object.keys(value).length === 0);
}

function initialYamlText(value: unknown) {
	return isEmptyValue(value) ? '' : toYamlText(value);
}

function parseOrUndefined(text: string) {
	try {
		return parseSchemaYamlEditorValue(text);
	} catch {
		return undefined;
	}
}
