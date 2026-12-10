import { createContext, Fragment, useContext, useLayoutEffect, useState } from 'react';

import { PinRawContext, StatusBanner } from '@/components/Primitives';
import { withoutSchemaDefaults } from '@/configValidation';
import { tr } from '@/i18n';
import { deepEqual, mergeEdits } from '@/mergeEdits';

// Rendered by a form that cannot represent its value: the drawer switches to
// raw mode, with the form disabled and `supports` explaining why.
export function UnsupportedInForm(props: { supports: string }) {
	const pin = useContext(PinRawContext);
	useLayoutEffect(() => {
		pin?.(tr('editorContracts.unsupportedInForm', { supports: props.supports }));
	}, [pin, props.supports]);
	return null;
}

// Receives an editor's current value, so a drawer can read it without
// submitting the form (and so without the editor's save validation).
export const EditorValueContext = createContext<((value: unknown) => void) | null>(null);

// The config schema path of the value an editor edits (see useMergedEdits).
export const EditorSchemaContext = createContext<string[] | null>(null);

export function useReportEditorValue(value: unknown) {
	useContext(EditorValueContext)?.(value);
}

// Structured editors save through this: `edited` is the value rebuilt from form
// state, and the first one seen is the editor's baseline. Returns the edit
// applied onto `original` (see mergeEdits) and any paths it would replace, so
// only fields the user changed are written. A new value has no original: its
// starting form output minus schema defaults (`schemaPath`, or
// EditorSchemaContext) stands in, so defaults nobody touched are left out; the
// same goes for fields and list entries the form adds later.
// Pass `edited` before any cleanup that drops modeled fields (e.g. implied
// defaults) and apply that cleanup to the result. `reset` makes a value loaded
// into the form (e.g. from raw mode) the new original, or with no value starts
// a new one from the form's next output.
export function useMergedEdits<T>(original: unknown, edited: T, schemaPath?: string[]) {
	const contextPath = useContext(EditorSchemaContext);
	const path = schemaPath ?? contextPath;
	const start = (value: unknown, first: T) =>
		value ?? (path ? withoutSchemaDefaults(first, path) : undefined);
	const [base, setBase] = useState<{ original: unknown; baseline: { value: T } | null }>(() => ({
		original: start(original, edited),
		baseline: { value: edited }
	}));
	useLayoutEffect(() => {
		if (!base.baseline)
			setBase({ original: start(base.original, edited), baseline: { value: edited } });
	});
	const reset = (value: unknown) => setBase({ original: value, baseline: null });
	const baseline = base.baseline ? base.baseline.value : edited;
	const merged =
		base.original === null || base.original === undefined
			? { value: edited, lost: [] as string[] }
			: mergeEdits(base.original, baseline, edited, (value, at) =>
					path ? withoutSchemaDefaults(value, path, at) : value
				);
	useReportEditorValue(merged.value);
	return { value: merged.value as T, lost: merged.lost, reset };
}

// For a flat settings form whose value is saved as a whole: each field keeps its `original`
// value until the form's output for that field differs from its output when the form opened.
export function useChangedFields<T extends Record<string, unknown>>(original: T, edited: T): T {
	const [start] = useState({ original, baseline: edited });
	const fields = new Set([...Object.keys(start.original), ...Object.keys(edited)]);
	return Object.fromEntries(
		[...fields].flatMap(field => {
			const value = deepEqual(start.baseline[field], edited[field])
				? start.original[field]
				: edited[field];
			return value === undefined ? [] : [[field, value]];
		})
	) as T;
}

// React keys for the rows of an editable list whose items have no identity of
// their own, so a removed row's inputs and state do not pass to the row after
// it. The keys live beside the list, never in the saved value. A row added at
// the end gets a new key as it renders. Call `remove` with the change that
// removes a row, outside any state updater (StrictMode runs those twice).
export function useRowKeys(length: number) {
	const [rows] = useState(() => ({ keys: [] as string[], next: 0 }));
	while (rows.keys.length < length) rows.keys.push(String(rows.next++));
	rows.keys.length = length;
	return { keys: rows.keys, remove: (index: number) => void rows.keys.splice(index, 1) };
}

export function LostFieldsWarning(props: { lost: string[] }) {
	if (!props.lost.length) return null;
	const paths = props.lost.filter(path => path !== '.');
	const marker = '__FIELDS__';
	const [before, after = ''] = tr('editorContracts.lostFieldsBody', { fields: marker }).split(
		marker
	);
	return (
		<StatusBanner state="warn" title={tr('editorContracts.lostFieldsTitle')}>
			{before}
			{paths.length === props.lost.length
				? paths.map((path, index) => (
						<Fragment key={path}>
							{index ? ', ' : null}
							<code>{path}</code>
						</Fragment>
					))
				: tr('editorContracts.lostFieldsParts')}
			{after}
		</StatusBanner>
	);
}
