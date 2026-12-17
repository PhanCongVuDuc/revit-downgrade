import type { ComposerTranslation } from 'vue-i18n';

import { pairPath, type Pair } from '@/shared/catalog/pairs';
import { SITE_NAME, type PageMeta } from '@/shared/seo/pageMeta';
import { authorNode, breadcrumbNode, graph, webApplicationNode, websiteNode } from '@/shared/seo/structuredData';

export interface ConvertPageMetaInput {
  routeName: string | symbol | null | undefined;
  routePath: string;
  pair: Pair | null;
  locale: string;
  t: ComposerTranslation;
  lp: (path: string) => string;
}

/** Builds page metadata and JSON-LD structured data for convert, pair, and job routes. */
export function buildConvertPageMeta(input: ConvertPageMetaInput): PageMeta {
  const { routeName, routePath, pair, locale, t, lp } = input;
  const appText = {
    inLanguage: locale,
    operatingSystem: t('convert.schema.operatingSystem'),
    browserRequirements: t('convert.schema.browserRequirements'),
  };

  if (routeName === 'job') {
    // A job's address belongs to one visitor; it is never a page to find in search.
    return { title: t('convert.pageTitle'), description: t('convert.description'), path: routePath, noindex: true };
  }

  if (pair) {
    const path = lp(pairPath(pair));
    const description = t('convert.pairPage.description', { ...pair });
    return {
      title: t('convert.pairPage.pageTitle', { ...pair }),
      description,
      path,
      jsonLd: [
        graph(
          authorNode(),
          websiteNode(t('convert.description'), locale),
          webApplicationNode({ name: t('convert.pairPage.title', { ...pair }), description, path, ...appText }),
          breadcrumbNode([
            { name: SITE_NAME, path: lp('/') },
            { name: t('convert.pairs.link', { ...pair }), path },
          ]),
        ),
      ],
    };
  }

  const description = t('convert.description');
  return {
    title: t('convert.pageTitle'),
    description,
    path: lp('/'),
    jsonLd: [
      graph(
        authorNode(),
        websiteNode(description, locale),
        webApplicationNode({ name: SITE_NAME, description, path: lp('/'), ...appText }),
      ),
    ],
  };
}
