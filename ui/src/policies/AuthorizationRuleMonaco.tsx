import '@/monacoWorkers';
import Editor from '@monaco-editor/react';

import { celEditorOptions, celLanguage, configureCelMonaco } from '@/celMonaco';
import { EditorLoading } from '@/components/EditorLoading';
import { monacoTheme } from '@/monacoWorkers';
import { useTheme } from '@/theme';

export function AuthorizationRuleMonaco(props: {
	value: string;
	onChange: (value: string) => void;
}) {
	const { theme } = useTheme();
	return (
		<Editor
			beforeMount={configureCelMonaco}
			language={celLanguage}
			loading={<EditorLoading />}
			theme={monacoTheme(theme)}
			value={props.value}
			onChange={value => props.onChange(value ?? '')}
			onMount={editor => editor.focus()}
			options={{
				...celEditorOptions,
				lineNumbers: 'off',
				wordWrap: 'on'
			}}
		/>
	);
}
