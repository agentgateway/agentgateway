import { Input } from 'antd';
import { useState } from 'react';

import { InputSuggestions } from '@/components/InputSuggestions';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { InlineRows } from '@/policies/InlineRows';
import { isRecord } from '@/policies/policyUtils';

const issuerPresets = [
	{
		label: 'Google',
		value: 'https://accounts.google.com',
		jwks: 'https://www.googleapis.com/oauth2/v3/certs'
	},
	{
		label: 'Microsoft Entra',
		value: 'https://login.microsoftonline.com/{tenant}/v2.0',
		jwks: 'https://login.microsoftonline.com/{tenant}/discovery/v2.0/keys'
	},
	{
		label: 'Okta',
		value: 'https://{yourOktaDomain}/oauth2/default',
		jwks: 'https://{yourOktaDomain}/oauth2/default/v1/keys'
	},
	{
		label: 'Auth0',
		value: 'https://{yourDomain}.auth0.com/',
		jwks: 'https://{yourDomain}.auth0.com/.well-known/jwks.json'
	},
	{
		label: 'Keycloak',
		value: 'http://localhost:7080/realms/{realm}',
		jwks: 'http://localhost:7080/realms/{realm}/protocol/openid-connect/certs'
	}
];

export function IssuerField(props: {
	value: string;
	onChange: (value: string) => void;
	onJwksUrl?: (url: string) => void;
	tooltip?: string;
}) {
	return (
		<Field label="Issuer" tooltip={props.tooltip} path="issuer">
			{(id, hintId, invalid) => (
				<>
					<Input
						id={id}
						aria-describedby={hintId}
						aria-invalid={invalid}
						value={props.value}
						onChange={event => props.onChange(event.target.value)}
						placeholder="https://issuer.example.com"
					/>
					<InputSuggestions
						inline
						label="Issuer presets"
						suggestions={issuerPresets}
						onPick={issuer => {
							props.onChange(issuer);
							const preset = issuerPresets.find(preset => preset.value === issuer);
							if (preset) props.onJwksUrl?.(preset.jwks);
						}}
					/>
				</>
			)}
		</Field>
	);
}

type Mode = 'strict' | 'optional' | 'permissive';

const hints = {
	strict: 'Require valid credentials on every request.',
	optional: 'Allow requests without credentials. Check credentials when supplied.',
	permissive: 'Allow requests even when credentials are missing or invalid.'
};

export function ValidationMode(
	props: { tooltip?: string } & (
		| {
				basic: true;
				value: Exclude<Mode, 'permissive'>;
				onChange: (mode: Exclude<Mode, 'permissive'>) => void;
		  }
		| { basic?: false; value: Mode; onChange: (mode: Mode) => void }
	)
) {
	return (
		<FieldGroup label="Validation mode" tooltip={props.tooltip} hint={hints[props.value]}>
			<SegmentedControl<Mode>
				ariaLabel="Validation mode"
				value={props.value}
				options={[
					{ value: 'strict', label: 'Strict' },
					{ value: 'optional', label: 'Optional' },
					...(props.basic ? [] : [{ value: 'permissive' as const, label: 'Permissive' }])
				]}
				onChange={mode => {
					if (mode !== 'permissive') props.onChange(mode);
					else if (!props.basic) props.onChange(mode);
				}}
			/>
		</FieldGroup>
	);
}

export function authListValues(values: string[]) {
	return [...new Set(values.map(value => value.trim()).filter(Boolean))];
}

export function AuthList(props: {
	label: string;
	noun: string;
	hint?: string;
	values: string[];
	placeholder: string;
	tooltip?: string;
	onChange: (values: string[]) => void;
}) {
	return (
		<FieldGroup label={props.label} tooltip={props.tooltip} hint={props.hint}>
			<InlineRows
				value={props.values}
				empty=""
				addLabel={`Add ${props.noun}`}
				deleteLabel={`Remove ${props.noun}`}
				rowClass={() => 'policy-field-row single'}
				onChange={props.onChange}
			>
				{(value, update) => (
					<Input
						aria-label={props.noun[0].toUpperCase() + props.noun.slice(1)}
						value={value}
						placeholder={props.placeholder}
						onChange={event => update(event.target.value)}
						onPressEnter={event => event.preventDefault()}
					/>
				)}
			</InlineRows>
		</FieldGroup>
	);
}

const sources = [
	{ value: 'url', label: 'Remote URL' },
	{ value: 'file', label: 'Local file' },
	{ value: 'inline', label: 'Inline JSON' }
] as const;

export function useSigningKeys(initial: unknown) {
	const [mode, setMode] = useState<'url' | 'file' | 'inline'>(
		isRecord(initial) && typeof initial.file === 'string'
			? 'file'
			: typeof initial === 'string'
				? 'inline'
				: 'url'
	);
	const [values, setValues] = useState(() => ({
		url: isRecord(initial) && typeof initial.url === 'string' ? initial.url : '',
		file: isRecord(initial) && typeof initial.file === 'string' ? initial.file : '',
		inline: typeof initial === 'string' ? initial : '{\n  "keys": []\n}'
	}));
	const [error, setError] = useState<string>();
	const text = values[mode];
	const trimmed = text.trim();
	const value = !trimmed
		? undefined
		: mode === 'url'
			? { url: trimmed }
			: mode === 'file'
				? { file: trimmed }
				: text;
	function validate() {
		if (mode === 'inline' && trimmed) {
			try {
				JSON.parse(text);
			} catch {
				setError('Inline JWKS must be valid JSON.');
				return false;
			}
		}
		return true;
	}
	function fields(tooltip?: string) {
		return (
			<>
				<FieldGroup label="JWKS source" tooltip={tooltip}>
					<SegmentedControl
						ariaLabel="JWKS source"
						value={mode}
						options={[...sources]}
						onChange={setMode}
					/>
				</FieldGroup>
				{mode === 'inline' ? (
					<FieldGroup
						label="Inline JWKS"
						path="jwks"
						hint={error}
						className={error ? 'invalid' : undefined}
					>
						<MiniMonacoEditor
							language="json"
							value={text}
							invalid={Boolean(error)}
							onChange={inline => {
								setValues({ ...values, inline });
								setError(undefined);
							}}
						/>
					</FieldGroup>
				) : (
					<Field label={mode === 'url' ? 'JWKS URL' : 'JWKS file'} path={`jwks.${mode}`}>
						<Input
							value={text}
							onChange={event => setValues({ ...values, [mode]: event.target.value })}
							placeholder={
								mode === 'url'
									? 'https://issuer.example.com/.well-known/jwks.json'
									: '/etc/agentgateway/jwks.json'
							}
						/>
					</Field>
				)}
			</>
		);
	}
	function setUrl(url: string) {
		setMode('url');
		setValues({ ...values, url });
	}
	return {
		value,
		validate,
		fields,
		setUrl,
		summary: sources.find(source => source.value === mode)?.label ?? ''
	};
}
