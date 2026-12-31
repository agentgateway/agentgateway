import Editor from '@monaco-editor/react';
import type * as Monaco from 'monaco-editor';
import { useEffect, useRef } from 'react';

import { EditorLoading } from '@/components/EditorLoading';
import {
	configureConfigYamlMonaco,
	installYamlKeySuggest,
	registerConfigYamlSchema
} from '@/configMonaco';
import { monacoTheme } from '@/monacoWorkers';
import { useTheme } from '@/theme';

export type SchemaYamlMonacoProps = {
	onChange: (value: string) => void;
	onSave?: () => void;
	path: string;
	schema: unknown;
	showLineNumbers?: boolean;
	value: string;
};

export function SchemaYamlMonaco(props: SchemaYamlMonacoProps) {
	const saveRef = useRef(props.onSave);
	const { theme } = useTheme();
	const schemaRef = useRef(props.schema);
	const monacoRef = useRef<typeof Monaco | null>(null);

	useEffect(() => {
		saveRef.current = props.onSave;
	}, [props.onSave]);

	useEffect(() => {
		schemaRef.current = props.schema;
		if (monacoRef.current) {
			registerConfigYamlSchema(monacoRef.current, props.path, props.schema);
		}
	}, [props.path, props.schema]);

	function beforeMount(monaco: typeof Monaco) {
		configureConfigYamlMonaco(monaco);
		registerConfigYamlSchema(monaco, props.path, schemaRef.current);
	}

	function onMount(editor: Monaco.editor.IStandaloneCodeEditor, monaco: typeof Monaco) {
		monacoRef.current = monaco;
		if (import.meta.env.DEV || import.meta.env.MODE === 'e2e') {
			window.__schemaYamlEditor = editor;
			window.__schemaYamlMonaco = monaco;
		}
		registerConfigYamlSchema(monaco, props.path, schemaRef.current);
		editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.KeyS, () => saveRef.current?.());
		installYamlKeySuggest(editor);
	}

	return (
		<Editor
			beforeMount={beforeMount}
			loading={<EditorLoading />}
			language="yaml"
			path={props.path}
			theme={monacoTheme(theme)}
			value={props.value}
			onChange={nextValue => props.onChange(nextValue ?? '')}
			onMount={onMount}
			options={{
				automaticLayout: true,
				copyWithSyntaxHighlighting: false,
				fontSize: 13,
				glyphMargin: false,
				lineDecorationsWidth: props.showLineNumbers === false ? 6 : undefined,
				lineNumbers: props.showLineNumbers === false ? 'off' : 'on',
				minimap: { enabled: false },
				quickSuggestions: { other: true, comments: false, strings: false },
				wordBasedSuggestions: 'off',
				fixedOverflowWidgets: true,
				renderLineHighlight: 'none',
				scrollBeyondLastLine: false,
				tabSize: 2,
				wordWrap: 'off'
			}}
		/>
	);
}

declare global {
	interface Window {
		__schemaYamlEditor?: Monaco.editor.IStandaloneCodeEditor;
		__schemaYamlMonaco?: typeof Monaco;
	}
}
