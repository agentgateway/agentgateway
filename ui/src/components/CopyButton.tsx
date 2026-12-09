import { Button } from 'antd';
import { Check, Clipboard, Copy } from 'lucide-react';
import { useEffect, useState } from 'react';

import { copyToClipboard } from '@/clipboard';
import { Tooltip } from '@/components/Primitives';
import { useLocale } from '@/i18n';

const layouts = {
	toolbar: { className: '', icon: Clipboard, size: 16, label: 'Copy' },
	key: { className: 'table-action', icon: Copy, size: 14, label: 'Copy key' },
	icon: { className: 'copy-button', icon: Copy, size: 11, label: 'Copy to clipboard' }
};

export function CopyButton(props: {
	value: string;
	disabled?: boolean;
	layout?: keyof typeof layouts;
}) {
	const { t } = useLocale();
	const layout = props.layout ?? 'toolbar';
	const { className, icon, size, label } = layouts[layout];
	const [result, setResult] = useState<{ value: string; copied: boolean }>();
	const feedback =
		result?.value === props.value ? (result.copied ? 'Copied' : 'Copy failed') : undefined;
	const Icon = feedback === 'Copied' ? Check : icon;
	const text = t(feedback ?? label);

	useEffect(() => {
		if (!result) return;
		const timeout = window.setTimeout(() => setResult(undefined), 1500);
		return () => window.clearTimeout(timeout);
	}, [result]);

	const button = (
		<Button
			type={layout === 'icon' ? 'text' : 'default'}
			size={layout === 'icon' ? 'small' : undefined}
			className={feedback === 'Copied' ? `${className} copied`.trim() : className}
			aria-label={text}
			title={layout === 'icon' ? text : undefined}
			disabled={props.disabled}
			icon={<Icon size={size} />}
			onClick={async () => {
				const copied = await copyToClipboard(props.value);
				setResult({ value: props.value, copied });
			}}
		>
			{layout === 'toolbar' ? text : layout === 'key' ? t('Copy') : null}
		</Button>
	);
	return layout === 'key' ? <Tooltip content={text}>{button}</Tooltip> : button;
}
