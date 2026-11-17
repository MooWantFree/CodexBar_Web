import {t} from '../lib/i18n';

export function OutputSpeed({row}) {
  const speed = row?.output_tokens_per_second;
  const details = [t('usage:outputSpeedDescription')];
  if (row?.timed_calls > 0) details.push(t('usage:estimatedWorkDetail', {
    value: (row.estimated_work_seconds / 60).toFixed(2),
  }));
  details.push(t('usage:timedCallsDetail', {
    timed: row?.timed_calls || 0, total: row?.calls || 0,
    percent: (row?.timing_coverage_percent || 0).toFixed(1),
  }), t('usage:outputSpeedCaveat'));
  return <span title={details.join('\n')}>{Number.isFinite(speed)
    ? t('usage:tokensPerSecond', {value: speed.toFixed(1)}) : '—'}</span>;
}
