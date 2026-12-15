import { Button, Input } from 'antd';
import { Equal, Minus, Plus, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';

import { useRowKeys } from '@/components/EditorContracts';
import { Tooltip } from '@/components/Primitives';
import { SourceMenu, type SourceOption } from '@/components/SourcedInput';
import type { HeaderModifier } from '@/gateway-config';

export type TransformationRow = [field: string, expression: string];

export function buildTransformation(
	rows: TransformationRow[],
	stage: 'transformation' | 'final transformation' | 'request metadata' | 'response metadata',
	errors: string[]
) {
	const fields = new Map<string, string>();
	for (const [name, expression] of rows) {
		const field = name.trim();
		const cel = expression.trim();
		if (!field && !cel) continue;
		if (!field) errors.push(`Enter a field name for the ${stage}.`);
		else if (stage === 'transformation' && field === 'model') {
			errors.push('Use Models → Custom → Outgoing model to change the model expression.');
		} else if (!cel) errors.push(`Enter a CEL expression for "${field}" in the ${stage}.`);
		else if (fields.has(field)) errors.push(`Duplicate field "${field}" in the ${stage}.`);
		if (field && cel) fields.set(field, cel);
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
	errors: string[]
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
		if (!value) errors.push(`Enter a value for the ${direction} header "${name}".`);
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

function InlineRows<T>(props: {
	value: T[];
	empty: T;
	addLabel: string;
	deleteLabel: string;
	onChange: (value: T[]) => void;
	rowClass?: (row: T) => string;
	children: (row: T, update: (next: T) => void) => ReactNode;
}) {
	const rows = props.value.length ? props.value : [props.empty];
	const keys = useRowKeys(rows.length);
	return (
		<div className="policy-field-list">
			{rows.map((row, index) => (
				<div className={props.rowClass?.(row) ?? 'policy-field-row'} key={keys.keys[index]}>
					{props.children(row, next =>
						props.onChange(rows.map((item, i) => (i === index ? next : item)))
					)}
					<Tooltip content={props.deleteLabel}>
						<Button
							type="text"
							danger
							disabled={!props.value.length}
							aria-label={props.deleteLabel}
							icon={<Trash2 size={15} />}
							onClick={() => {
								keys.remove(index);
								props.onChange(rows.filter((_, i) => i !== index));
							}}
						/>
					</Tooltip>
				</div>
			))}
			<Button
				type="link"
				size="small"
				icon={<Plus size={14} />}
				onClick={() => props.onChange([...rows, props.empty])}
			>
				{props.addLabel}
			</Button>
		</div>
	);
}

const celInput = {
	className: 'mono-input',
	'aria-label': 'CEL expression',
	placeholder: 'CEL expression',
	autoSize: { minRows: 1, maxRows: 6 },
	spellCheck: false
};

export function ExpressionFields(props: {
	value: TransformationRow[];
	metadata?: boolean;
	onChange: (value: TransformationRow[]) => void;
}) {
	const label = props.metadata ? 'Metadata key' : 'Field name';
	return (
		<InlineRows<TransformationRow>
			value={props.value}
			empty={['', '']}
			addLabel={props.metadata ? 'Add metadata' : 'Add field'}
			deleteLabel={props.metadata ? 'Delete metadata' : 'Delete field'}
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
					<Input.TextArea
						{...celInput}
						value={expression}
						onChange={event => update([field, event.target.value])}
					/>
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
				row.operation === 'remove' ? 'policy-field-row remove' : 'policy-field-row modify'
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
