import { Button, Divider, Input } from 'antd';
import { Equal, ListFilter, Plus, Regex, Trash2 } from 'lucide-react';
import type { ReactNode } from 'react';

import { useRowKeys } from '@/components/EditorContracts';
import { Tooltip } from '@/components/Primitives';
import { SourceMenu } from '@/components/SourcedInput';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import type { LlmModel } from '@/types';

type ModelMatches = NonNullable<LlmModel['matches']>;
type ModelMatch = ModelMatches[number];
type HeaderMatch = NonNullable<ModelMatch['headers']>[number];

export function ModelMatchesEditor(props: {
	matches: ModelMatches;
	onChange: (matches: ModelMatches) => void;
}) {
	const matches: ModelMatches = props.matches.length
		? props.matches
		: [{ headers: [{ name: '', value: { exact: '' } }] }];
	const rows = useRowKeys(matches.length);

	function updateMatch(index: number, match: ModelMatch) {
		props.onChange(matches.map((item, itemIndex) => (itemIndex === index ? match : item)));
	}

	function removeMatch(index: number) {
		rows.remove(index);
		props.onChange(matches.filter((_, itemIndex) => itemIndex !== index));
	}

	const addGroup = (
		<Button
			type="link"
			size="small"
			icon={<Plus size={14} />}
			onClick={() =>
				props.onChange([...props.matches, { headers: [{ name: '', value: { exact: '' } }] }])
			}
		>
			Add group
		</Button>
	);

	return (
		<CollapsiblePolicySection
			icon={<ListFilter size={17} />}
			title="Matches"
			description="Requests must match every header in at least one group."
			defaultOpen={props.matches.length > 0}
			bodyClassName="policy-field-list"
		>
			{matches.map((match, index) => (
				<MatchGroup
					key={rows.keys[index]}
					match={match}
					placeholder={!props.matches.length}
					onChange={next => updateMatch(index, next)}
					onRemove={() => removeMatch(index)}
					addGroup={index === matches.length - 1 ? addGroup : null}
				/>
			))}
		</CollapsiblePolicySection>
	);
}

export function normalizeMatches(matches: LlmModel['matches'] | null | undefined) {
	const next = (matches ?? [])
		.map(match => ({
			...match,
			headers: (match.headers ?? []).filter(header => header.name.trim())
		}))
		.filter(match => (match.headers?.length ?? 0) > 0);
	return next.length ? next : undefined;
}

function MatchGroup(props: {
	placeholder: boolean;
	addGroup: ReactNode;
	match: ModelMatch;
	onChange: (match: ModelMatch) => void;
	onRemove: () => void;
}) {
	const headers = props.match.headers ?? [];
	const rows = useRowKeys(headers.length);

	function updateHeader(index: number, header: HeaderMatch) {
		props.onChange({
			...props.match,
			headers: headers.map((item, itemIndex) => (itemIndex === index ? header : item))
		});
	}

	function removeHeader(index: number) {
		if (headers.length === 1) {
			props.onRemove();
			return;
		}
		rows.remove(index);
		props.onChange({
			...props.match,
			headers: headers.filter((_, itemIndex) => itemIndex !== index)
		});
	}

	return (
		<>
			{headers.map((header, index) => (
				<HeaderMatchRow
					key={rows.keys[index]}
					header={header}
					placeholder={props.placeholder}
					onChange={next => updateHeader(index, next)}
					onRemove={() => removeHeader(index)}
				/>
			))}
			<div className="button-row">
				<Button
					type="link"
					size="small"
					icon={<Plus size={14} />}
					onClick={() =>
						props.onChange({
							...props.match,
							headers: [...(props.placeholder ? [] : headers), { name: '', value: { exact: '' } }]
						})
					}
				>
					Add header
				</Button>
				{!headers.length ? (
					<Button type="text" size="small" onClick={props.onRemove}>
						Remove group
					</Button>
				) : null}
				{props.addGroup}
			</div>
			{!props.addGroup ? <Divider plain>or</Divider> : null}
		</>
	);
}

function HeaderMatchRow(props: {
	placeholder: boolean;
	header: HeaderMatch;
	onChange: (header: HeaderMatch) => void;
	onRemove: () => void;
}) {
	const value = props.header.value;
	const pattern = value && typeof value === 'object' ? value : { exact: '' };
	const mode = 'regex' in pattern ? 'regex' : 'exact';
	const text = 'regex' in pattern ? pattern.regex : pattern.exact;

	return (
		<div className="policy-field-row">
			<Input
				aria-label="Header name"
				value={props.header.name}
				onChange={event => props.onChange({ ...props.header, name: event.target.value })}
				placeholder="Header name"
			/>
			<Input
				aria-label="Header value"
				prefix={
					<SourceMenu<'exact' | 'regex'>
						ariaLabel="Match type"
						value={mode}
						options={[
							{ value: 'exact', label: 'Exact', description: 'Exact', icon: <Equal size={14} /> },
							{ value: 'regex', label: 'Regex', description: 'Regex', icon: <Regex size={14} /> }
						]}
						onChange={next =>
							props.onChange({
								...props.header,
								value: next === 'regex' ? { regex: text } : { exact: text }
							})
						}
					/>
				}
				value={text}
				onChange={event => {
					const next = event.target.value;
					props.onChange({
						...props.header,
						value: mode === 'regex' ? { regex: next } : { exact: next }
					});
				}}
				placeholder={mode === 'regex' ? 'Pattern' : 'Header value'}
			/>
			<Tooltip content="Remove header condition">
				<Button
					type="text"
					danger
					disabled={props.placeholder}
					aria-label="Remove header condition"
					icon={<Trash2 size={15} />}
					onClick={props.onRemove}
				/>
			</Tooltip>
		</div>
	);
}
