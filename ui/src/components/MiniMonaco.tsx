import Editor from '@monaco-editor/react';

import { celEditorOptions, celLanguage, configureCelMonaco } from '@/celMonaco';
import { EditorLoading } from '@/components/EditorLoading';
import { configureConfigYamlMonaco } from '@/configMonaco';
import { monacoTheme } from '@/monacoWorkers';
import { useTheme } from '@/theme';

export type MiniMonacoProps = {
	language: 'cel' | 'json' | 'yaml';
	onChange: (value: string) => void;
	onSubmit?: () => void;
	placeholder?: string;
	value: string;
};

export function MiniMonaco(props: MiniMonacoProps) {
	const monacoLanguage = props.language === 'cel' ? celLanguage : props.language;
	const { theme } = useTheme();
	return (
		<Editor
			beforeMount={
				props.language === 'cel'
					? configureCelMonaco
					: props.language === 'yaml'
						? configureConfigYamlMonaco
						: undefined
			}
			language={monacoLanguage}
			loading={<EditorLoading />}
			theme={monacoTheme(theme)}
			value={props.value}
			onChange={value => props.onChange(value ?? '')}
			onMount={(editor, monaco) => {
				editor.layout();
				if (props.onSubmit) {
					editor.addCommand(monaco.KeyMod.CtrlCmd | monaco.KeyCode.Enter, () => props.onSubmit?.());
				}
			}}
			options={{
				...(props.language === 'cel' ? celEditorOptions : {}),
				padding: { top: 4 },
				automaticLayout: true,
				copyWithSyntaxHighlighting: false,
				fontSize: 13,
				glyphMargin: false,
				lineDecorationsWidth: 10,
				lineNumbers: 'off',
				folding: false,
				minimap: { enabled: false },
				quickSuggestions:
					props.language === 'cel' ? { other: true, comments: false, strings: false } : false,
				renderLineHighlight: 'none',
				scrollBeyondLastLine: false,
				scrollbar: {
					vertical: 'hidden',
					verticalScrollbarSize: 0,
					alwaysConsumeMouseWheel: false
				},
				tabSize: 2,
				wordWrap: 'on',
				placeholder: props.placeholder
			}}
		/>
	);
}
