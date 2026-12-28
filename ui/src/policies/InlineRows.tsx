import { Button, Input } from 'antd';
import { Plus, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';

import { useRowKeys } from '@/components/EditorContracts';
import { InputSuggestions } from '@/components/InputSuggestions';
import { FieldGroup, Tooltip } from '@/components/Primitives';

export function InlineRows<T>(props: {
	value: T[];
	empty: T;
	addLabel: string;
	actions?: ReactNode;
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
			<div className="policy-field-actions">
				<Button
					type="link"
					size="small"
					icon={<Plus size={14} />}
					onClick={() => props.onChange([...props.value, props.empty])}
				>
					{props.addLabel}
				</Button>
				{props.actions}
			</div>
		</div>
	);
}

export function HeaderNameList(props: {
	label: string;
	tooltip?: string;
	hint?: string;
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
		<FieldGroup label={props.label} tooltip={props.tooltip} hint={props.hint}>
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

export function uniqueNames(values: string[]) {
	const unique = new Map<string, string>();
	for (const entry of values) {
		const value = entry.trim();
		if (value) unique.set(value.toLowerCase(), value);
	}
	return [...unique.values()];
}
