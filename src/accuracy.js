import { t } from './i18n.js';

export function accuracy(status) {
  if (!status?.scanMethod) return '';
  const method = status.scanMethod === 'mft' ? t('accuracy.mft') : t('accuracy.walk');
  const links = status.hardlinksDeduplicated ? t('accuracy.dedup') : t('accuracy.duplicate');
  const skipped = status.scanMethod === 'mft'
    ? t('accuracy.records', { count: status.unread })
    : t('accuracy.folders', { count: status.unread });
  return [method, links, skipped].join(' · ');
}

export function scopeLabel(statuses) {
  const ready = statuses.filter((s) => s.generation);
  const count = ready.filter((s) => s.searchable).length;
  return count === ready.length
    ? t('search.allIndexed', { count })
    : t('search.limited', { count, total: ready.length });
}

export function precisionSummary(statuses) {
  const estimated = statuses.filter((s) => !s.hardlinksDeduplicated || s.unread);
  if (!estimated.length) return '';
  return estimated.length === statuses.length ? t('accuracy.estimate') : t('accuracy.partial');
}
