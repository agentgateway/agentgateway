import { Button, Checkbox, Input } from 'antd';
import { Plus, SlidersHorizontal, Trash2 } from 'lucide-react';

import { useRowKeys } from '@/components/EditorContracts';
import { Tooltip } from '@/components/Primitives';
import { tr } from '@/i18n';
import { CollapsiblePolicySection } from '@/policies/PolicyLayout';
import type { LlmModel } from '@/types';

type ModelMatches = NonNullable<LlmModel['matches']>;
type ModelMatch = ModelMatches[number];
type HeaderMatch = NonNullable<ModelMatch['headers']>[number];

export function ModelMatchesEditor(props: {
	matches: ModelMatches;
	onChange: (matches: ModelMatches) => void;
}) {
	const matches = props.matches;
	const rows = useRowKeys(matches.length);

	function updateMatch(index: number, match: ModelMatch) {
		props.onChange(matches.map((item, itemIndex) => (itemIndex === index ? match : item)));
	}

	function removeMatch(index: number) {
		rows.remove(index);
		props.onChange(matches.filter((_, itemIndex) => itemIndex !== index));
	}

	return (
		<CollapsiblePolicySection
			icon={<SlidersHorizontal size={17} />}
			title={tr('models.matches.title')}
			description={tr('models.matches.description')}
			defaultOpen={matches.length > 0}
		>
			{matches.length ? (
				<div className="policy-editor-stack compact">
					{matches.map((match, index) => (
						<MatchCard
							key={rows.keys[index]}
							index={index}
							match={match}
							onChange={next => updateMatch(index, next)}
							onRemove={() => removeMatch(index)}
						/>
					))}
				</div>
			) : (
				<div className="empty-inline">{tr('models.matches.empty')}</div>
			)}
			<div className="button-row">
				<Button
					icon={<Plus size={16} />}
					onClick={() =>
						props.onChange([...matches, { headers: [{ name: '', value: { exact: '' } }] }])
					}
				>
					{tr('models.matches.addMatch')}
				</Button>
			</div>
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

function MatchCard(props: {
	index: number;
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
		rows.remove(index);
		props.onChange({
			...props.match,
			headers: headers.filter((_, itemIndex) => itemIndex !== index)
		});
	}

	return (
		<section className="match-card">
			<div className="match-card-header">
				<span />
				<Tooltip content={tr('models.matches.removeMatch')}>
					<Button
						danger
						aria-label={tr('models.matches.removeMatchAria', { index: props.index + 1 })}
						icon={<Trash2 size={15} />}
						onClick={props.onRemove}
					/>
				</Tooltip>
			</div>
			<div className="match-card-body">
				{headers.length ? (
					<div className="match-header-list">
						{headers.map((header, index) => (
							<HeaderMatchRow
								key={rows.keys[index]}
								header={header}
								onChange={next => updateHeader(index, next)}
								onRemove={() => removeHeader(index)}
							/>
						))}
					</div>
				) : (
					<div className="empty-inline">{tr('models.matches.noHeaders')}</div>
				)}
				<Button
					size="small"
					icon={<Plus size={16} />}
					onClick={() =>
						props.onChange({
							...props.match,
							headers: [...headers, { name: '', value: { exact: '' } }]
						})
					}
				>
					{tr('models.matches.addHeader')}
				</Button>
			</div>
		</section>
	);
}

function HeaderMatchRow(props: {
	header: HeaderMatch;
	onChange: (header: HeaderMatch) => void;
	onRemove: () => void;
}) {
	const value = props.header.value;
	const mode = value && typeof value === 'object' && 'regex' in value ? 'regex' : 'exact';
	const text =
		value && typeof value === 'object'
			? 'regex' in value
				? value.regex
				: 'exact' in value
					? value.exact
					: ''
			: '';
	const setMode = (regex: boolean) =>
		props.onChange({
			...props.header,
			value: regex ? { regex: text } : { exact: text }
		});
	const setText = (next: string) =>
		props.onChange({
			...props.header,
			value: mode === 'regex' ? { regex: next } : { exact: next }
		});

	return (
		<div className="header-match-row">
			<Input
				aria-label={tr('models.matches.headerName')}
				value={props.header.name}
				onChange={event => props.onChange({ ...props.header, name: event.target.value })}
				placeholder={tr('models.matches.headerName')}
			/>
			<Input
				aria-label={tr('models.matches.headerValue')}
				value={text}
				onChange={event => setText(event.target.value)}
				placeholder={
					mode === 'regex'
						? tr('models.matches.regexValuePlaceholder')
						: tr('models.matches.exactValuePlaceholder')
				}
			/>
			<Checkbox checked={mode === 'regex'} onChange={event => setMode(event.target.checked)}>
				{tr('models.matches.regex')}
			</Checkbox>
			<Tooltip content={tr('models.matches.removeHeader')}>
				<Button
					danger
					aria-label={tr('models.matches.removeHeader')}
					icon={<Trash2 size={15} />}
					onClick={props.onRemove}
				/>
			</Tooltip>
		</div>
	);
}
