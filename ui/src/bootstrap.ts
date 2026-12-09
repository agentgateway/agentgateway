import { storedLocale } from '@/i18n';
import { applyMonacoLocale } from '@/monacoLocale';

applyMonacoLocale(storedLocale());
void import('@/main');
