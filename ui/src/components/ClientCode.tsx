import { Button } from 'antd';

import { CopyButton } from '@/components/CopyButton';

export function ClientCode({
	code,
	language,
	filename
}: {
	code: string;
	language: string;
	filename?: string;
}) {
	return (
		<div className="client-code-wrap">
			<pre className="client-code-block">
				<code>{code}</code>
			</pre>
			<div className="client-code-copy">
				<span className="client-code-language">
					{filename ??
						(language === 'bash'
							? 'Terminal'
							: language === 'text'
								? 'Settings'
								: language.toUpperCase())}
				</span>
				<div className="button-row">
					<CopyButton value={code} />
					{filename && (
						<Button
							type="primary"
							download={filename}
							href={`data:text/plain;charset=utf-8,${encodeURIComponent(code)}`}
						>
							Download
						</Button>
					)}
				</div>
			</div>
		</div>
	);
}
