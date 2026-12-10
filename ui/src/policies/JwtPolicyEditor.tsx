import { Button, Input } from 'antd';
import { DatabaseZap, FileKey2, Globe2, ShieldCheck } from 'lucide-react';
import { useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup } from '@/components/Primitives';
import type { JWTValidationOptions, LocalJwtConfig } from '@/gateway-config';
import { tr } from '@/i18n';
import {
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { ListEditor } from '@/policies/ListEditor';
import { OptionCards } from '@/policies/PolicyFormControls';
import { PolicySection } from '@/policies/PolicyLayout';
import { cleanEmpty, toText } from '@/policies/policyUtils';
import type { JwtPolicy } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type JwtMode = 'strict' | 'optional' | 'permissive';
type JwksMode = 'file' | 'url' | 'inline';

type JwtDraft = Omit<JwtPolicy, 'location' | 'jwtValidationOptions'> & {
	location?: unknown;
	jwtValidationOptions?: {
		requiredClaims?: string[];
	};
};

const commonClaims = ['exp', 'nbf', 'aud', 'iss', 'sub'] as const;

function getModeOptions(): Array<{
	value: JwtMode;
	label: string;
	description: string;
}> {
	return [
		{
			value: 'strict',
			label: tr('policies.jwt.modeStrict'),
			description: tr('policies.jwt.modeStrictDescription')
		},
		{
			value: 'optional',
			label: tr('policies.jwt.modeOptional'),
			description: tr('policies.jwt.modeOptionalDescription')
		},
		{
			value: 'permissive',
			label: tr('policies.jwt.modePermissive'),
			description: tr('policies.jwt.modePermissiveDescription')
		}
	];
}

function getJwksOptions(): Array<{
	value: JwksMode;
	label: string;
	description: string;
}> {
	return [
		{
			value: 'url',
			label: tr('policies.jwt.jwksRemoteUrl'),
			description: tr('policies.jwt.jwksRemoteUrlDescription')
		},
		{
			value: 'file',
			label: tr('policies.jwt.jwksLocalFile'),
			description: tr('policies.jwt.jwksLocalFileDescription')
		},
		{
			value: 'inline',
			label: tr('policies.jwt.jwksInlineJson'),
			description: tr('policies.jwt.jwksInlineJsonDescription')
		}
	];
}

export function JwtPolicyEditor(props: {
	formId?: string;
	jwt: JwtDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (jwt: JwtPolicy) => void;
}) {
	const initialJwks = props.jwt?.jwks;
	const initialJwksMode: JwksMode =
		isRecord(initialJwks) && typeof initialJwks.url === 'string'
			? 'url'
			: isRecord(initialJwks) && typeof initialJwks.file === 'string'
				? 'file'
				: initialJwks
					? 'inline'
					: 'url';

	const [mode, setMode] = useState<JwtMode>(props.jwt?.mode ?? 'optional');
	const [location, setLocation] = useState(() => authorizationLocationFrom(props.jwt?.location));
	const [issuer, setIssuer] = useState(props.jwt?.issuer ?? '');
	const [audiences, setAudiences] = useState(props.jwt?.audiences ?? []);
	const [jwksMode, setJwksMode] = useState<JwksMode>(initialJwksMode);
	const [jwksFile, setJwksFile] = useState(
		isRecord(initialJwks) && typeof initialJwks.file === 'string' ? initialJwks.file : ''
	);
	const [jwksUrl, setJwksUrl] = useState(
		isRecord(initialJwks) && typeof initialJwks.url === 'string' ? initialJwks.url : ''
	);
	const [jwksInline, setJwksInline] = useState(
		initialJwksMode === 'inline' ? toText(initialJwks ?? { keys: [] }) : '{\n  "keys": []\n}'
	);
	const [requiredClaims, setRequiredClaims] = useState(
		() => new Set(props.jwt?.jwtValidationOptions?.requiredClaims ?? ['exp'])
	);
	const [inlineError, setInlineError] = useState<string | null>(null);

	const preview = buildJwtPolicy();
	const merged = useMergedEdits(props.jwt, preview);

	if (props.jwt && 'providers' in props.jwt) {
		return <UnsupportedInForm supports={tr('policies.jwt.unsupportedMultiIssuer')} />;
	}

	function buildJwtPolicy() {
		return {
			...(cleanEmpty({
				mode,
				location: authorizationLocationToValue(location),
				issuer,
				audiences,
				jwks: buildJwks()
			}) as JwtPolicy),
			jwtValidationOptions: {
				requiredClaims: Array.from(requiredClaims)
			}
		} as JwtPolicy;
	}

	function buildJwks() {
		if (jwksMode === 'file') return jwksFile.trim() ? { file: jwksFile.trim() } : undefined;
		if (jwksMode === 'url') return jwksUrl.trim() ? { url: jwksUrl.trim() } : undefined;
		return jwksInline.trim() ? jwksInline : undefined;
	}

	function save() {
		if (jwksMode === 'inline') {
			try {
				JSON.parse(jwksInline);
			} catch {
				setInlineError(tr('policies.jwt.inlineJwksInvalidJson'));
				return;
			}
		}
		props.onSave(merged.value);
	}

	const modeOptions = getModeOptions();
	const jwksOptions = getJwksOptions();

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				save();
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<PolicySection
				icon={<ShieldCheck size={17} />}
				title={tr('policies.jwt.enforcementTitle')}
				description={tr('policies.jwt.enforcementDescription')}
			>
				<FieldGroup
					label={tr('policies.jwt.validationMode')}
					tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'mode')}
				>
					<OptionCards value={mode} options={modeOptions} onChange={setMode} />
				</FieldGroup>
			</PolicySection>

			<PolicySection
				icon={jwksMode === 'url' ? <DatabaseZap size={17} /> : <FileKey2 size={17} />}
				title={tr('policies.jwt.signingKeysTitle')}
				description={tr('policies.jwt.signingKeysDescription')}
			>
				<FieldGroup
					label={tr('policies.jwt.jwksSource')}
					tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'jwks')}
				>
					<OptionCards value={jwksMode} options={jwksOptions} onChange={setJwksMode} />
				</FieldGroup>
				{jwksMode === 'file' ? (
					<Field
						label={tr('policies.jwt.jwksFile')}
						tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'jwks')}
						path="jwks.file"
					>
						<Input
							value={jwksFile}
							onChange={event => setJwksFile(event.target.value)}
							placeholder="./manifests/jwt/pub-key"
						/>
					</Field>
				) : jwksMode === 'url' ? (
					<Field
						label={tr('policies.jwt.jwksUrl')}
						tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'jwks')}
						path="jwks.url"
					>
						<Input
							value={jwksUrl}
							onChange={event => setJwksUrl(event.target.value)}
							placeholder="https://issuer.example.com/.well-known/jwks.json"
						/>
					</Field>
				) : (
					<FieldGroup
						label={tr('policies.jwt.inlineJwks')}
						tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'jwks')}
						className={inlineError ? 'invalid' : undefined}
						hint={inlineError ?? undefined}
						path="jwks"
					>
						<MiniMonacoEditor
							language="json"
							value={jwksInline}
							invalid={Boolean(inlineError)}
							onChange={value => {
								setJwksInline(value);
								setInlineError(null);
							}}
						/>
					</FieldGroup>
				)}
			</PolicySection>

			<PolicySection
				icon={<Globe2 size={17} />}
				title={tr('policies.jwt.tokenValidationTitle')}
				description={tr('policies.jwt.tokenValidationDescription')}
			>
				<Field
					label={tr('policies.jwt.issuer')}
					tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'issuer')}
					path="issuer"
				>
					<Input
						value={issuer}
						onChange={event => setIssuer(event.target.value)}
						placeholder="https://issuer.example.com"
					/>
				</Field>

				<ListEditor
					label={tr('policies.jwt.audiences')}
					tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'audiences')}
					values={audiences}
					placeholder="api://gateway"
					emptyText={tr('policies.jwt.noAudienceRestriction')}
					onChange={setAudiences}
				/>

				<FieldGroup
					label={tr('policies.jwt.requiredClaims')}
					tooltip={props.help.field<JWTValidationOptions>('JWTValidationOptions', 'requiredClaims')}
				>
					<div className="method-grid">
						{commonClaims.map(claim => (
							<Button
								shape="round"
								type={requiredClaims.has(claim) ? 'primary' : 'default'}
								aria-pressed={requiredClaims.has(claim)}
								key={claim}
								onClick={() => setRequiredClaims(current => toggleClaim(current, claim))}
							>
								{claim}
							</Button>
						))}
					</div>
				</FieldGroup>
			</PolicySection>

			<CredentialLocationSetting
				value={location}
				help={props.help}
				defaultDescription={tr('policies.authorizationLocation.defaultBearerShort')}
				description={tr('policies.jwt.locationOverrideDescription')}
				onChange={setLocation}
			/>
		</form>
	);
}

function toggleClaim(values: Set<string>, value: string) {
	const next = new Set(values);
	if (next.has(value)) {
		next.delete(value);
	} else {
		next.add(value);
	}
	return next;
}

function isRecord(value: unknown): value is Record<string, unknown> {
	return Boolean(value && typeof value === 'object' && !Array.isArray(value));
}
