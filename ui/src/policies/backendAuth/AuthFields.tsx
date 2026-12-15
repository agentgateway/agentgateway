import { type ReactNode, useState } from 'react';

import { InputSuggestions } from '@/components/InputSuggestions';
import { FieldGroup } from '@/components/Primitives';
import { PolicySteps } from '@/policies/PolicyLayout';
import { ExpressionFields, type TransformationRow } from '@/policies/TransformationFields';

export function AuthSteps(props: {
	guided?: boolean;
	steps: { title: string; summary?: string; content: ReactNode }[];
}) {
	const [active, setActive] = useState<number | null>(0);
	// Keep required fields registered with the drawer while their step is closed.
	return (
		<PolicySteps
			guided={props.guided}
			keepMounted
			active={active}
			onChange={setActive}
			steps={props.steps}
		/>
	);
}

export function authPairs(rows: TransformationRow[]) {
	return rows
		.filter(([name]) => name.trim())
		.map(([name, value]): TransformationRow => [name.trim(), value]);
}

export function AuthPairs(props: {
	label: string;
	noun: string;
	keyPlaceholder?: string;
	tooltip?: string;
	value: TransformationRow[];
	onChange: (rows: TransformationRow[]) => void;
	plain?: boolean;
	suggestions?: string[];
	hint?: string;
}) {
	const keys = authPairs(props.value).map(([name]) => name);
	const duplicate = new Set(keys).size !== keys.length;
	const partial = props.value.some(([key, value]) =>
		key.trim() ? !props.plain && !value.trim() : !!value.trim()
	);
	return (
		<FieldGroup
			label={props.label}
			tooltip={props.tooltip}
			missing={partial || duplicate || undefined}
			hint={duplicate ? 'Use a different name for each entry.' : props.hint}
		>
			<ExpressionFields
				value={props.value}
				onChange={props.onChange}
				plain={props.plain}
				keyPlaceholder={props.keyPlaceholder ?? 'Name'}
				noun={props.noun}
				actions={
					props.suggestions && (
						<InputSuggestions
							inline
							label={`${props.label} suggestions`}
							suggestions={props.suggestions.filter(key => !keys.includes(key))}
							onPick={name => {
								const rows = [...props.value];
								const blank = rows.findIndex(([key]) => !key.trim());
								if (blank < 0) rows.push([name, '']);
								else rows[blank] = [name, rows[blank][1]];
								props.onChange(rows);
							}}
						/>
					)
				}
			/>
		</FieldGroup>
	);
}
