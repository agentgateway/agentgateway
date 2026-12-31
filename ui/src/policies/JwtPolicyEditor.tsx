import { Button } from 'antd';
import { useContext, useState } from 'react';

import { LostFieldsWarning, UnsupportedInForm, useMergedEdits } from '@/components/EditorContracts';
import { FieldGroup } from '@/components/Primitives';
import type { JWTValidationOptions, LocalJwtConfig } from '@/gateway-config';
import {
	AuthList,
	authListValues,
	IssuerField,
	useSigningKeys,
	ValidationMode
} from '@/policies/AuthenticationFields';
import {
	authorizationLocationFrom,
	authorizationLocationToValue,
	CredentialLocationSetting
} from '@/policies/AuthorizationLocation';
import { IdentifyOnlyContext } from '@/policies/IdentifyOnly';
import { PolicySteps } from '@/policies/PolicyLayout';
import { cleanEmpty } from '@/policies/policyUtils';
import type { JwtPolicy } from '@/policies/types';
import type { SchemaHelp } from '@/schemaHelp';

type JwtMode = 'strict' | 'optional' | 'permissive';

type JwtDraft = Omit<JwtPolicy, 'location' | 'jwtValidationOptions'> & {
	location?: unknown;
	jwtValidationOptions?: {
		requiredClaims?: string[];
	};
};

const commonClaims = ['exp', 'nbf', 'aud', 'iss', 'sub'] as const;

export function JwtPolicyEditor(props: {
	formId?: string;
	jwt: JwtDraft | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (jwt: JwtPolicy) => void;
}) {
	const identifyOnly = useContext(IdentifyOnlyContext);
	const keys = useSigningKeys(props.jwt?.jwks);
	const [step, setStep] = useState<number | null>(0);
	const [mode, setMode] = useState<JwtMode>(props.jwt?.mode ?? 'optional');
	const [location, setLocation] = useState(() => authorizationLocationFrom(props.jwt?.location));
	const [issuer, setIssuer] = useState(props.jwt?.issuer ?? '');
	const [audiences, setAudiences] = useState(props.jwt?.audiences ?? []);
	const [requiredClaims, setRequiredClaims] = useState(
		() => new Set(props.jwt?.jwtValidationOptions?.requiredClaims ?? ['exp'])
	);

	const preview = buildJwtPolicy();
	const merged = useMergedEdits(props.jwt, preview);

	if (props.jwt && 'providers' in props.jwt) {
		return <UnsupportedInForm supports="a single issuer" />;
	}

	function buildJwtPolicy() {
		return {
			...(cleanEmpty({
				mode,
				location: authorizationLocationToValue(location),
				issuer,
				audiences: authListValues(audiences),
				jwks: keys.value
			}) as JwtPolicy),
			jwtValidationOptions: {
				requiredClaims: Array.from(requiredClaims)
			}
		} as JwtPolicy;
	}

	function save() {
		if (!keys.validate()) {
			setStep(1);
			return;
		}
		props.onSave(merged.value);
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
			{merged.warning}
			<LostFieldsWarning lost={merged.lost} />
			{identifyOnly ? null : (
				<ValidationMode
					value={mode}
					onChange={setMode}
					tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'mode')}
				/>
			)}
			<PolicySteps
				active={step}
				onChange={setStep}
				steps={[
					{
						title: 'Issuer and audiences',
						summary: issuer,
						content: (
							<>
								<IssuerField
									value={issuer}
									onChange={setIssuer}
									onJwksUrl={keys.setUrl}
									tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'issuer')}
								/>
								<AuthList
									label="Audiences"
									noun="audience"
									tooltip={props.help.field<LocalJwtConfig>('LocalJwtConfig', 'audiences')}
									values={audiences}
									placeholder="api://gateway"
									onChange={setAudiences}
								/>
							</>
						)
					},
					{
						title: 'Signing keys',
						validate: keys.validate,
						summary: keys.value ? keys.summary : 'Required',
						content: keys.fields(props.help.field<LocalJwtConfig>('LocalJwtConfig', 'jwks'))
					},
					{
						title: 'Advanced',
						summary: location.mode === 'default' ? '' : 'Custom credential location',
						content: (
							<>
								<FieldGroup
									label="Required claims"
									tooltip={props.help.field<JWTValidationOptions>(
										'JWTValidationOptions',
										'requiredClaims'
									)}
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
								<CredentialLocationSetting
									value={location}
									help={props.help}
									defaultDescription="Default: Authorization: Bearer token"
									description="Override where this policy reads the JWT from."
									onChange={setLocation}
								/>
							</>
						)
					}
				]}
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
