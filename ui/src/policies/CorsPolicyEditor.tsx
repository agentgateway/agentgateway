import { Button, Input } from 'antd';
import { useState } from 'react';

import { LostFieldsWarning, useMergedEdits } from '@/components/EditorContracts';
import { InputSuggestions } from '@/components/InputSuggestions';
import { Field, FieldGroup } from '@/components/Primitives';
import { InlineRows } from '@/policies/InlineRows';
import { OptionCheckbox } from '@/policies/PolicyFormControls';
import { cleanEmpty, toggleStringSet } from '@/policies/policyUtils';
import type { SchemaHelp } from '@/schemaHelp';
import type { CorsPolicy } from '@/types';

const corsMethods = ['GET', 'POST', 'PUT', 'PATCH', 'DELETE', 'OPTIONS'] as const;

export function CorsPolicyEditor(props: {
	formId?: string;
	cors: CorsPolicy | null | undefined;
	help: SchemaHelp;
	saving: boolean;
	onSave: (cors: CorsPolicy) => void;
}) {
	const [origins, setOrigins] = useState(props.cors?.allowOrigins ?? []);
	const [allowCredentials, setAllowCredentials] = useState(Boolean(props.cors?.allowCredentials));
	const [maxAge, setMaxAge] = useState(props.cors?.maxAge ?? '');
	const [allMethods, setAllMethods] = useState(Boolean(props.cors?.allowMethods?.includes('*')));
	const [methods, setMethods] = useState(
		() =>
			new Set(
				(props.cors ? (props.cors.allowMethods ?? []) : ['GET', 'POST']).filter(
					method => method !== '*'
				)
			)
	);
	const [allHeaders, setAllHeaders] = useState(
		props.cors ? Boolean(props.cors.allowHeaders?.includes('*')) : true
	);
	const [headers, setHeaders] = useState(
		(props.cors?.allowHeaders ?? []).filter(header => header !== '*')
	);
	const [exposeHeaders, setExposeHeaders] = useState(props.cors?.exposeHeaders ?? []);
	const merged = useMergedEdits(
		props.cors,
		buildCorsPolicy({
			origins,
			allMethods,
			methods,
			allHeaders,
			headers,
			exposeHeaders,
			allowCredentials,
			maxAge
		})
	);

	return (
		<form
			id={props.formId}
			className="policy-editor-stack"
			onSubmit={event => {
				event.preventDefault();
				props.onSave(merged.value);
			}}
		>
			<LostFieldsWarning lost={merged.lost} />
			<CorsList
				label="Allowed origins"
				tooltip={props.help.field<CorsPolicy>('CorsSerde', 'allowOrigins')}
				values={origins}
				placeholder="http://localhost:19000"
				onChange={setOrigins}
				origin
			/>
			<FieldGroup
				label="Allowed methods"
				tooltip={props.help.field<CorsPolicy>('CorsSerde', 'allowMethods')}
			>
				<div className="method-grid">
					<Button
						shape="round"
						className="choice-pill"
						type={allMethods ? 'primary' : 'default'}
						aria-pressed={allMethods}
						onClick={() => setAllMethods(current => !current)}
					>
						ALL
					</Button>
					{corsMethods.map(method => {
						const active = !allMethods && methods.has(method);
						return (
							<Button
								shape="round"
								className="choice-pill"
								type={active ? 'primary' : 'default'}
								aria-pressed={active}
								disabled={allMethods}
								key={method}
								onClick={() => setMethods(current => toggleStringSet(current, method))}
							>
								{method}
							</Button>
						);
					})}
				</div>
			</FieldGroup>
			<FieldGroup
				label="Allowed headers"
				tooltip={props.help.field<CorsPolicy>('CorsSerde', 'allowHeaders')}
			>
				<OptionCheckbox
					checked={allHeaders}
					onChange={setAllHeaders}
					title="Allow all request headers"
					description="Accept any request header in browser preflight checks"
				/>
			</FieldGroup>
			{!allHeaders ? (
				<CorsList
					label="Header allowlist"
					values={headers}
					placeholder="authorization"
					suggestions={['authorization', 'content-type', 'mcp-session-id']}
					onChange={setHeaders}
				/>
			) : null}
			<CorsList
				label="Expose headers"
				tooltip={props.help.field<CorsPolicy>('CorsSerde', 'exposeHeaders')}
				values={exposeHeaders}
				placeholder="mcp-session-id"
				suggestions={['mcp-session-id', 'x-request-id']}
				onChange={setExposeHeaders}
			/>
			<div className="form-grid">
				<FieldGroup
					label="Credentials"
					className="cors-credentials"
					tooltip={props.help.field<CorsPolicy>('CorsSerde', 'allowCredentials')}
				>
					<OptionCheckbox
						checked={allowCredentials}
						onChange={setAllowCredentials}
						title="Allow credentials"
					/>
				</FieldGroup>
				<Field
					label="Max age"
					path="maxAge"
					tooltip={props.help.field<CorsPolicy>('CorsSerde', 'maxAge')}
				>
					<Input
						value={maxAge}
						onChange={event => setMaxAge(event.target.value)}
						placeholder="24h"
					/>
				</Field>
			</div>
		</form>
	);
}

function CorsList(props: {
	label: string;
	tooltip?: string;
	values: string[];
	placeholder: string;
	onChange: (values: string[]) => void;
	suggestions?: string[];
	origin?: boolean;
}) {
	const noun = props.origin ? 'origin' : 'header';
	const existing = new Set(props.values.map(value => value.trim().toLowerCase()));
	function insert(value: string) {
		if (existing.has(value.toLowerCase())) return;
		const next = [...props.values];
		const blank = next.findIndex(item => !item.trim());
		next[blank < 0 ? next.length : blank] = value;
		props.onChange(next);
	}
	return (
		<FieldGroup label={props.label} tooltip={props.tooltip}>
			<InlineRows<string>
				value={props.values}
				empty=""
				addLabel={`Add ${noun}`}
				deleteLabel={`Remove ${noun}`}
				rowClass={() => 'policy-field-row single'}
				onChange={props.onChange}
				actions={
					props.origin ? (
						<Button
							type="link"
							size="small"
							disabled={existing.has(window.location.origin.toLowerCase())}
							onClick={() => insert(window.location.origin)}
						>
							Add current origin
						</Button>
					) : props.suggestions ? (
						<InputSuggestions
							inline
							label={`${props.label} suggestions`}
							suggestions={props.suggestions.filter(value => !existing.has(value.toLowerCase()))}
							onPick={insert}
						/>
					) : null
				}
			>
				{(value, update) => (
					<Input
						aria-label={props.origin ? 'Origin' : 'Header name'}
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

function corsValues(values: string[]) {
	const unique = new Map<string, string>();
	for (const entry of values) {
		const value = entry.trim();
		if (value) unique.set(value.toLowerCase(), value);
	}
	return [...unique.values()];
}

function buildCorsPolicy(args: {
	origins: string[];
	allMethods: boolean;
	methods: Set<string>;
	allHeaders: boolean;
	headers: string[];
	exposeHeaders: string[];
	allowCredentials: boolean;
	maxAge: string;
}): CorsPolicy {
	return cleanEmpty({
		allowOrigins: corsValues(args.origins),
		allowHeaders: args.allHeaders ? ['*'] : corsValues(args.headers),
		allowMethods: args.allMethods ? ['*'] : Array.from(args.methods),
		exposeHeaders: corsValues(args.exposeHeaders),
		allowCredentials: args.allowCredentials ? true : undefined,
		maxAge: args.maxAge.trim() || undefined
	}) as CorsPolicy;
}
