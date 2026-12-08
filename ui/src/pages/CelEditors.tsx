import '@/monacoWorkers';
import Editor from '@monaco-editor/react';
import type * as Monaco from 'monaco-editor';

import { celEditorOptions, celLanguage, configureCelMonaco } from '@/celMonaco';
import { EditorLoading } from '@/components/EditorLoading';
import { configureConfigYamlMonaco } from '@/configMonaco';
import { monacoTheme } from '@/monacoWorkers';
import { useTheme } from '@/theme';

type CelEditorProps = {
	value: string;
	onChange: (value: string) => void;
	onRun: () => void;
};

export function CelExpressionEditor(props: CelEditorProps) {
	const { theme } = useTheme();
	return (
		<Editor
			beforeMount={configureCelMonaco}
			language={celLanguage}
			loading={<EditorLoading />}
			theme={monacoTheme(theme)}
			value={props.value}
			onChange={value => props.onChange(value ?? '')}
			onMount={(editor, monaco) => registerRunShortcut(editor, monaco, props.onRun)}
			options={{
				...celEditorOptions,
				lineNumbers: 'off'
			}}
		/>
	);
}

export function CelContextEditor(props: CelEditorProps) {
	const { theme } = useTheme();
	return (
		<Editor
			beforeMount={configureConfigYamlMonaco}
			language="yaml"
			loading={<EditorLoading />}
			path="cel-request-context.yaml"
			theme={monacoTheme(theme)}
			value={props.value}
			onChange={value => props.onChange(value ?? '')}
			onMount={(editor, monaco) => registerRunShortcut(editor, monaco, props.onRun)}
			options={{
				minimap: { enabled: false },
				fontSize: 13,
				renderLineHighlight: 'none',
				scrollBeyondLastLine: false,
				copyWithSyntaxHighlighting: false
			}}
		/>
	);
}

function registerRunShortcut(
	editor: Monaco.editor.IStandaloneCodeEditor,
	monaco: typeof Monaco,
	run: () => void
) {
	editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.Enter, run);
}
