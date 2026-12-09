import { Button } from 'antd';
import { useEffect } from 'react';

import { apiBase } from '@/api/base';
import logoDark from '@/assets/agw-dark.svg';
import logoLight from '@/assets/agw-light.svg';
import { useLocale } from '@/i18n';
import { withBasePath } from '@/uiBase';

export function LoginPage() {
	const { t } = useLocale();
	const returnTo = withBasePath(
		new URLSearchParams(window.location.search).get('returnTo') || '/ui',
		apiBase
	);
	const query = new URLSearchParams({ returnTo });

	useEffect(() => {
		document.title = t('Sign in · Agentgateway');
		document.documentElement.dataset.theme =
			localStorage.getItem('theme') ??
			(window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light');
	}, [t]);

	return (
		<main className="login-page">
			<section className="login-card" aria-labelledby="login-heading">
				<div className="login-brand">
					<img className="brand-logo brand-logo-light" src={logoLight} alt="agentgateway" />
					<img className="brand-logo brand-logo-dark" src={logoDark} alt="agentgateway" />
				</div>
				<h1 id="login-heading">{t('Sign in')}</h1>
				<p>{t('Sign in with your organization’s identity provider to continue.')}</p>
				<Button type="primary" size="large" block href={`${apiBase}/api/auth/login?${query}`}>
					{t('Sign in with SSO')}
				</Button>
			</section>
		</main>
	);
}
