import { Input } from 'antd';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { type ReactNode, useState } from 'react';

import { InputSuggestions } from '@/components/InputSuggestions';
import { MiniMonacoEditor } from '@/components/MiniMonacoEditor';
import { Field, FieldGroup, SegmentedControl } from '@/components/Primitives';
import { InlineRows } from '@/policies/InlineRows';
import { isRecord } from '@/policies/policyUtils';

const issuerSuggestions = [
	{ label: 'Google', value: 'https://accounts.google.com' },
	{
		label: 'Microsoft Entra',
		value: 'https://login.microsoftonline.com/{tenant}/v2.0'
	},
	{ label: 'Okta', value: 'https://{yourOktaDomain}/oauth2/default' },
	{ label: 'Auth0', value: 'https://{yourDomain}.auth0.com/' },
	{ label: 'Keycloak', value: 'http://localhost:7080/realms/{realm}' }
];

export function IssuerField(props: {
	value: string;
	onChange: (value: string) => void;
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
						suggestions={issuerSuggestions}
						onPick={props.onChange}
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

export function audienceValues(values: string[]) {
	return [...new Set(values.map(value => value.trim()).filter(Boolean))];
}

export function Audiences(props: {
	values: string[];
	placeholder: string;
	tooltip?: string;
	onChange: (values: string[]) => void;
}) {
	return (
		<FieldGroup label="Audiences" tooltip={props.tooltip}>
			<InlineRows
				value={props.values}
				empty=""
				addLabel="Add audience"
				deleteLabel="Remove audience"
				rowClass={() => 'policy-field-row single'}
				onChange={props.onChange}
			>
				{(value, update) => (
					<Input
						aria-label="Audience"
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

export function AuthSteps(props: {
	active: number | null;
	onChange: (index: number | null) => void;
	steps: { title: string; summary: string; content: ReactNode }[];
}) {
	return (
		<div className="auth-steps">
			{props.steps.map(({ title, summary, content }, index) => {
				const open = props.active === index;
				return (
					<section
						key={title}
						aria-label={title}
						className={open ? 'model-step open' : 'model-step'}
					>
						<button
							type="button"
							className="model-step-header model-advanced-toggle"
							aria-expanded={open}
							onClick={() => props.onChange(open ? null : index)}
						>
							<span className="model-step-number" aria-hidden="true">
								{index + 1}
							</span>
							<strong>{title}</strong>
							{!open && <span className="model-step-summary">{summary}</span>}
							{open ? <ChevronDown size={16} /> : <ChevronRight size={16} />}
						</button>
						{open && <div className="model-step-body policy-form-section-body">{content}</div>}
					</section>
				);
			})}
		</div>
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
		if (mode === 'inline') {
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
	return {
		value,
		validate,
		fields,
		summary: sources.find(source => source.value === mode)?.label ?? ''
	};
}
