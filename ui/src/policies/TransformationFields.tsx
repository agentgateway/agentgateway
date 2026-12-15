import { Input } from 'antd';
import { Equal, Minus, Plus } from 'lucide-react';
import type { ReactNode } from 'react';

import { SourceMenu, type SourceOption } from '@/components/SourcedInput';
import type { HeaderModifier } from '@/gateway-config';
import { InlineRows } from '@/policies/InlineRows';

export type TransformationRow = [field: string, expression: string];

export function buildTransformation(
	rows: TransformationRow[],
	stage: string,
	errors: string[],
	plain = false
) {
	const fields = new Map<string, string>();
	for (const [name, expression] of rows) {
		const field = name.trim();
		const cel = expression.trim();
		if (!field && !cel) continue;
		if (!field) errors.push(`Enter a field name for the ${stage}.`);
		else if (stage === 'transformation' && field === 'model') {
			errors.push('Use Models → Custom → Outgoing model to change the model expression.');
		} else if (!cel && !plain)
			errors.push(`Enter a CEL expression for "${field}" in the ${stage}.`);
		else if (fields.has(field)) errors.push(`Duplicate field "${field}" in the ${stage}.`);
		if (field && (cel || plain)) fields.set(field, plain ? expression : cel);
	}
	return fields.size ? Object.fromEntries(fields) : null;
}

export type HeaderRow = {
	operation: 'set' | 'add' | 'remove';
	name: string;
	value: string;
};

export function headerRows(headers: HeaderModifier | null | undefined): HeaderRow[] {
	return [
		...Object.entries(headers?.set ?? {}).map(([name, value]) => ({
			operation: 'set' as const,
			name,
			value
		})),
		...Object.entries(headers?.add ?? {}).map(([name, value]) => ({
			operation: 'add' as const,
			name,
			value
		})),
		...(headers?.remove ?? []).map(name => ({ operation: 'remove' as const, name, value: '' }))
	];
}

export function buildHeaderModifier(
	rows: HeaderRow[],
	direction: 'request' | 'response',
	errors: string[],
	valueType: 'literal' | 'cel'
) {
	const headers: HeaderModifier = {};
	const seen = new Set<string>();
	for (const row of rows) {
		const name = row.name.trim();
		const { operation, value } = row;
		if (!name && (!value || operation === 'remove')) continue;
		if (!name) {
			errors.push(`Enter a name for the ${direction} header.`);
			continue;
		}
		if (operation === 'remove') {
			headers.remove ??= [];
			headers.remove.push(name);
			continue;
		}
		if (valueType === 'cel' && !value.trim())
			errors.push(`Enter a CEL expression for the ${direction} header "${name}".`);
		const key = `${operation}:${name.toLowerCase()}`;
		if (seen.has(key)) errors.push(`Duplicate ${direction} header "${name}" for ${operation}.`);
		seen.add(key);
		headers[operation] = { ...headers[operation], [name]: value };
	}
	return Object.keys(headers).length ? headers : null;
}

const operations: SourceOption<HeaderRow['operation']>[] = [
	{ value: 'set', label: 'Set', description: 'Set or replace', icon: <Equal size={14} /> },
	{ value: 'add', label: 'Add', description: 'Add another value', icon: <Plus size={14} /> },
	{ value: 'remove', label: 'Remove', description: 'Remove', icon: <Minus size={14} /> }
];

export const celInput = {
	className: 'mono-input',
	'aria-label': 'CEL expression',
	placeholder: 'CEL expression',
	autoSize: { minRows: 1, maxRows: 6 },
	spellCheck: false
};

export function ExpressionFields(props: {
	value: TransformationRow[];
	metadata?: boolean;
	noun?: string;
	actions?: ReactNode;
	plain?: boolean;
	keyPlaceholder?: string;
	onChange: (value: TransformationRow[]) => void;
}) {
	const noun = props.noun ?? (props.metadata ? 'metadata' : 'field');
	const label = props.keyPlaceholder ?? (props.metadata ? 'Metadata key' : 'Field name');
	return (
		<InlineRows<TransformationRow>
			value={props.value}
			empty={['', '']}
			addLabel={`Add ${noun}`}
			deleteLabel={`Delete ${noun}`}
			actions={props.actions}
			onChange={props.onChange}
		>
			{([field, expression], update) => (
				<>
					<Input
						aria-label={label}
						placeholder={label}
						value={field}
						onChange={event => update([event.target.value, expression])}
					/>
					{props.plain ? (
						<Input
							aria-label="Value"
							placeholder="Value"
							value={expression}
							onChange={event => update([field, event.target.value])}
						/>
					) : (
						<Input.TextArea
							{...celInput}
							value={expression}
							onChange={event => update([field, event.target.value])}
						/>
					)}
				</>
			)}
		</InlineRows>
	);
}

export function HeaderModifierEditor(props: {
	value: HeaderRow[];
	cel?: boolean;
	onChange: (value: HeaderRow[]) => void;
}) {
	return (
		<InlineRows<HeaderRow>
			value={props.value}
			empty={{ operation: 'set', name: '', value: '' }}
			addLabel="Add header"
			deleteLabel="Delete header change"
			rowClass={row =>
				row.operation === 'remove' ? 'policy-field-row single' : 'policy-field-row modify'
			}
			onChange={props.onChange}
		>
			{(row, update) => (
				<>
					<Input
						aria-label="Header name"
						prefix={
							<SourceMenu
								ariaLabel="Header operation"
								value={row.operation}
								options={operations}
								onChange={operation => update({ ...row, operation })}
							/>
						}
						placeholder="Header name"
						value={row.name}
						onChange={event => update({ ...row, name: event.target.value })}
					/>
					{row.operation !== 'remove' ? (
						props.cel ? (
							<Input.TextArea
								{...celInput}
								value={row.value}
								onChange={event => update({ ...row, value: event.target.value })}
							/>
						) : (
							<Input
								aria-label="Header value"
								placeholder="Header value"
								value={row.value}
								onChange={event => update({ ...row, value: event.target.value })}
							/>
						)
					) : null}
				</>
			)}
		</InlineRows>
	);
}
