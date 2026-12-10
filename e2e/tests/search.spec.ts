import { test, expect } from "@playwright/test";
import { backdateFileMtimes } from "../helpers/mtime";
import { createDir, createRepo, readState, seedRepo, uploadFile } from "../helpers/api";

test.beforeAll(async () => {
  const state = readState();
  await seedRepo(state.baseURL, state.adminToken, "search-repo");
});

// seadroid's Pro search path calls GET /api2/search/ with search_repo="all"
// (RepoViewModel.searchPro). The server must treat "all" as a scope keyword,
// not a repo id, or it filters out every repo and returns no results.
test("api2 search with search_repo=all returns matches (seadroid Pro path)", async ({ request }) => {
  const state = readState();
  const res = await request.get("/api2/search/", {
    params: { q: "alpha", search_repo: "all", search_type: "all", page: "1", per_page: "20" },
    headers: { authorization: `Bearer ${state.adminToken}` },
  });
  expect(res.ok()).toBeTruthy();
  const data = await res.json();
  expect(data.total).toBeGreaterThan(0);
  const paths = data.results.map((r: { fullpath: string }) => r.fullpath);
  expect(paths).toContain("/alpha.txt");
});

test("search navigates to the results page", async ({ page }) => {
  await page.goto("/libraries/");
  await page.locator(".js-quick-search").fill("alpha");
  await page.locator(".js-quick-search").press("Enter");
  await page.waitForURL(/\/search\/\?q=alpha/);
});

test("search renders filename matches", async ({ page }) => {
  await page.goto("/search/?q=alpha");
  const results = page.locator("#search-results li");
  await expect(results.first()).toBeVisible();
  await expect(results.locator("a").filter({ hasText: "alpha.txt" }).first()).toBeVisible();
});

test("the search page keeps the standard shell", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/search/?q=alpha");
  await expect(page.locator("#search-results li").first()).toBeVisible();
  await expect(page.locator("header .js-quick-search")).toBeVisible();
  await expect(page.locator(".js-repo-filter")).toBeVisible();
  await expect(page.locator("#search-pager")).toBeHidden();
});

test("search with no matches shows the empty state", async ({ page }) => {
  await page.goto("/search/?q=zzz-no-such-file");
  await expect(page.locator("#search-results li")).toHaveCount(0);
  await expect(page.locator("#search-empty")).toBeVisible();
  await expect(page.getByText(/no results/i)).toBeVisible();
  await expect(page.locator("#search-empty .nf-empty-card")).toBeVisible();
  await expect(page.locator(".nf-search-sort")).toBeHidden();
  await expect(page.locator('[data-f="empty-hint-plain"]')).toBeVisible();
  await expect(page.locator('[data-f="empty-actions-plain"]')).toBeVisible();
  await expect(page.locator('[data-f="empty-actions-filtered"]')).toBeHidden();

  const cardGeometry = await page.evaluate(() => {
    const card = document.querySelector(".nf-empty-card")?.getBoundingClientRect();
    const main = document.querySelector(".nf-search-main")?.getBoundingClientRect();
    if (!card || !main) return null;
    return { card: card.width, main: main.width };
  });
  expect(cardGeometry).not.toBeNull();
  expect(Math.abs(cardGeometry!.card - cardGeometry!.main)).toBeLessThanOrEqual(1);
});

test("empty state focuses the query box", async ({ page }) => {
  await page.goto("/search/?q=zzz-no-such-file");
  await page.locator('[data-f="empty-actions-plain"] .js-search-focus').click();
  await expect(page.locator(".js-search-input")).toBeFocused();
});

test("empty state offers clear-filters when a filter caused the miss", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-reset-empty-repo");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "resetemptyonly.txt", "resetemptyonly");

  await page.goto("/search/?q=resetemptyonly&search_ftypes=image");
  await expect(page.locator("#search-empty")).toBeVisible();
  await expect(page.locator('[data-f="empty-hint-filtered"]')).toBeVisible();
  await expect(page.locator('[data-f="empty-hint-plain"]')).toBeHidden();
  await expect(page.locator('[data-f="empty-actions-filtered"]')).toBeVisible();
  await expect(page.locator('[data-f="empty-actions-plain"]')).toBeHidden();
  await expect(page.locator(".nf-search-sort")).toBeHidden();

  const reset = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      !response.url().includes("search_ftypes=image"),
  );
  await page
    .locator('#search-empty [data-f="empty-actions-filtered"] .js-search-reset-filters')
    .click();
  await reset;
  await expect(page.locator("#search-results li")).toHaveCount(1);
  await expect(page.locator("#search-empty")).toBeHidden();
  await expect(page).toHaveURL(/\/search\/\?q=resetemptyonly$/);
});

test("filename-only toggle updates the query", async ({ page }) => {
  await page.goto("/search/?q=alpha");
  await expect(page.locator("#search-results li").first()).toBeVisible();
  await page.locator('input[name="search_filename_only"]').check({ force: true });
  await page.waitForURL(/search_filename_only=true/);
  await expect(page.locator("#search-results li").first()).toBeVisible();
});

test("filters update the list without a full page reload", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-filter-repo");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "filteronly.txt", "filteronly text");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "filteronly.png", "filteronly image");

  await page.goto("/search/?q=filteronly");
  await expect(page.locator("#search-results li")).toHaveCount(2);

  // A file-type change is fetched, not submitted: the URL updates and the list
  // is replaced in place.
  const filtered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=image"),
  );
  await page.locator('input[name="search_ftypes"][value="image"]').check({ force: true });
  await filtered;
  await expect(page).toHaveURL(/search_ftypes=image/);
  await expect(page.locator("#search-results li")).toHaveCount(1);
  await expect(page.locator("#search-results li a").first()).toHaveText("filteronly.png");

  // Back restores the previous filter state without a document navigation.
  await page.goBack();
  await expect(page.locator("#search-results li")).toHaveCount(2);
});

test("typing shows filename suggestions and Enter selects one", async ({ page }) => {
  await page.route("**/api/search/suggest/**", (route) =>
    route.fulfill({
      json: {
        suggestions: [
          {
            text: "project-plan.md",
            kind: "file",
            repo_id: "repo-1",
            repo_name: "Docs",
            fullpath: "/project-plan.md",
          },
        ],
      },
    })
  );
  await page.goto("/search/");
  await page.locator(".js-search-input").fill("proj");
  const box = page.locator("#search-suggest");
  await expect(box).toBeVisible();
  await expect(box.locator(".nf-suggest-item")).toHaveCount(1);
  await page.locator(".js-search-input").press("ArrowDown");
  await page.locator(".js-search-input").press("Enter");
  await expect(page).toHaveURL(/\/search\/\?q=project-plan/);
});

test("advanced filters and sort apply in place", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-sort-repo");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "sortonly-01.txt", "sortonly text");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "sortonly-02.txt", "sortonly text");

  await page.goto("/search/?q=sortonly");
  await expect(page.locator("#search-results li")).toHaveCount(2);

  // The URL keeps the page-level preset, while the in-place request must send
  // the epoch bound the JSON endpoint actually understands.
  const timeFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes("time_from=") &&
      !response.url().includes("time_range="),
  );
  await page.locator('input[name="time_range"][value="day"]').check({ force: true });
  await timeFiltered;
  await expect(page).toHaveURL(/time_range=day/);
  await expect(page.locator("#search-filters .nf-filter-head .js-search-reset-filters")).toBeVisible();

  const modified = page.locator('.js-search-sort-opt[data-sort-value="modified"]');
  await expect(modified).toHaveAttribute("href", /sort=modified/);
  const sorted = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("sort=modified"),
  );
  await modified.click();
  await sorted;
  await expect(page).toHaveURL(/sort=modified/);
  await expect(modified).toHaveAttribute("aria-current", "true");
  await expect(page.locator('.js-search-sort-opt[data-sort-value="relevance"]')).not.toHaveAttribute(
    "aria-current",
    "true",
  );

  const unsorted = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") && !response.url().includes("sort=modified"),
  );
  await page.locator('.js-search-sort-opt[data-sort-value="relevance"]').click();
  await unsorted;
  await expect(page).toHaveURL(/search\/?\?q=sortonly&time_range=day$/);
  await expect(page.locator('.js-search-sort-opt[data-sort-value="relevance"]')).toHaveAttribute(
    "aria-current",
    "true",
  );

  // Reset must actually clear the page-level preset, not just hide the button.
  const resetDone = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && !response.url().includes("time_from="),
  );
  await page.locator("#search-filters .nf-filter-head .js-search-reset-filters").click();
  await resetDone;
  await expect(page).toHaveURL(/\/search\/\?q=sortonly$/);
  await expect(page.locator('input[name="time_range"][value=""]')).toBeChecked();
  await expect(page.locator("#search-filters .nf-filter-head .js-search-reset-filters")).toBeHidden();
});

test("library and folder filters narrow the results in place", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-scope-repo");
  const otherId = await createRepo(state.baseURL, state.adminToken, "search-scope-other");
  await createDir(state.baseURL, state.adminToken, repoId, "/docs");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "scopeonly-root.txt", "scope root");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/docs", "scopeonly-note.txt", "scope note");
  await uploadFile(state.baseURL, state.adminToken, otherId, "/", "scopeonly-other.txt", "scope other");

  await page.goto("/search/?q=scopeonly");
  const rows = page.locator("#search-results li");
  await expect(rows).toHaveCount(3);

  // The page URL keeps the library id, while the JSON request must send it as
  // `search_repo`; the old request leaked `search_repo_id`, which the API ignored.
  const libraryFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes(`search_repo=${repoId}`) &&
      !response.url().includes("search_repo_id="),
  );
  await page.locator(`input[name="search_repo_id"][value="${repoId}"]`).check({ force: true });
  await libraryFiltered;
  await expect(page).toHaveURL(new RegExp(`search_repo_id=${repoId}`));
  await expect(rows).toHaveCount(2);
  await expect(page.locator("#search-results")).not.toContainText("scopeonly-other.txt");

  // Scope and concrete library are one choice: picking a scope clears the
  // library, and the API receives the scope keyword through `search_repo`.
  const scopeFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes("search_repo=mine") &&
      !response.url().includes("search_repo_id="),
  );
  await page.locator('input[name="search_repo"][value="mine"]').check({ force: true });
  await scopeFiltered;
  await expect(page.locator('input[name="search_repo_id"][value=""]')).toBeChecked();
  await expect(rows).toHaveCount(3);
  await expect(page).toHaveURL(/search_repo=mine/);

  // A folder context must survive the next in-place filter refresh: the API
  // rejects search_path unless the same request names the single library.
  await page.goto(`/search/?q=scopeonly&search_repo_id=${repoId}&search_path=/docs`);
  await expect(rows).toHaveCount(1);
  const pathFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes(`search_repo=${repoId}`) &&
      response.url().includes("search_path=%2Fdocs"),
  );
  await page.locator('input[name="search_ftypes"][value="text"]').check({ force: true });
  await pathFiltered;
  await expect(page.locator("#search-query-error")).toBeHidden();
  await expect(rows).toHaveCount(1);
  await expect(page).toHaveURL(/search_path=%2Fdocs/);
  await expect(page).toHaveURL(new RegExp(`search_repo_id=${repoId}`));
});

test("time and size presets apply in place", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-metric-repo");
  const prefix = "metriconly";
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", `${prefix}-old-small.txt`, "old small");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", `${prefix}-new-small.txt`, "new small");
  await uploadFile(
    state.baseURL,
    state.adminToken,
    repoId,
    "/",
    `${prefix}-new-large.bin`,
    new Uint8Array(2 * 1024 * 1024),
  );
  const sixWeeksAgo = Math.floor(Date.now() / 1000) - 40 * 24 * 60 * 60;
  expect(backdateFileMtimes(`${prefix}-old-small`, sixWeeksAgo)).toBeGreaterThan(0);

  await page.goto(`/search/?q=${prefix}`);
  const rows = page.locator("#search-results li");
  await expect(rows).toHaveCount(3);

  const timeFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes("time_from=") &&
      !response.url().includes("time_range="),
  );
  await page.locator('input[name="time_range"][value="day"]').check({ force: true });
  await timeFiltered;
  await expect(page).toHaveURL(/time_range=day/);
  await expect(rows).toHaveCount(2);
  await expect(page.locator("#search-results")).not.toContainText(`${prefix}-old-small.txt`);

  const timeCleared = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && !response.url().includes("time_from="),
  );
  await page.locator('input[name="time_range"][value=""]').check({ force: true });
  await timeCleared;
  await expect(rows).toHaveCount(3);

  const sizeFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes("size_to=1048576") &&
      !response.url().includes("size_range="),
  );
  await page.locator('input[name="size_range"][value="small"]').check({ force: true });
  await sizeFiltered;
  await expect(page).toHaveURL(/size_range=small/);
  await expect(rows).toHaveCount(2);
  await expect(page.locator("#search-results")).not.toContainText(`${prefix}-new-large.bin`);
});

test("file type and custom extensions clear each other", async ({ page }) => {
  await page.goto("/search/?q=alpha");
  await expect(page.locator("#search-results li").first()).toBeVisible();

  const imageFiltered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=image"),
  );
  await page.locator('input[name="search_ftypes"][value="image"]').check({ force: true });
  await imageFiltered;
  await expect(page.locator('input[name="input_fexts"]')).toHaveValue("");

  const extensionFiltered = page.waitForResponse(
    (response) =>
      response.url().includes("/api2/search/") &&
      response.url().includes("input_fexts=txt") &&
      !response.url().includes("search_ftypes=image"),
  );
  const extensions = page.locator('input[name="input_fexts"]');
  await extensions.fill("txt");
  await extensions.press("Tab");
  await extensionFiltered;
  await expect(page.locator('input[name="search_ftypes"][value=""]')).toBeChecked();
  await expect(page).toHaveURL(/input_fexts=txt/);
  await expect(page).not.toHaveURL(/search_ftypes=image/);
});

test("search uses the full content width and has no row action menu", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-layout-repo");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "layoutonly-01.txt", "layout");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "layoutonly-02.txt", "layout");

  await page.setViewportSize({ width: 1920, height: 1080 });
  await page.goto("/search/?q=layoutonly");
  await expect(page.locator("#search-results li")).toHaveCount(2);

  const geometry = await page.evaluate(() => {
    const main = document.querySelector("main");
    const pageColumn = document.querySelector(".nf-search-page");
    const commandRow = document.querySelector(".nf-search-row");
    if (!main || !pageColumn || !commandRow) return null;
    const mainBox = main.getBoundingClientRect();
    const pageBox = pageColumn.getBoundingClientRect();
    const style = getComputedStyle(main);
    return {
      leftGap: pageBox.left - (mainBox.left + parseFloat(style.paddingLeft)),
      rightGap: mainBox.right - parseFloat(style.paddingRight) - pageBox.right,
      commandWidth: commandRow.getBoundingClientRect().width,
    };
  });
  expect(geometry).not.toBeNull();
  expect(Math.abs(geometry!.leftGap)).toBeLessThanOrEqual(1);
  expect(Math.abs(geometry!.rightGap)).toBeLessThanOrEqual(1);
  expect(geometry!.commandWidth).toBeLessThanOrEqual(881);

  await expect(page.locator("#search-results .js-search-more")).toHaveCount(0);
  await expect(page.locator("#search-results .nf-srh-act")).toHaveCount(0);
  await expect(page.locator(".nf-search-sort")).toBeVisible();

  const borders = await page.evaluate(() => {
    const list = document.querySelector("#search-results");
    const rows = document.querySelectorAll("#search-results li");
    if (!list || rows.length < 2) return null;
    return {
      top: getComputedStyle(list).borderTopWidth,
      first: getComputedStyle(rows[0]).borderBottomWidth,
      last: getComputedStyle(rows[rows.length - 1]).borderBottomWidth,
    };
  });
  expect(borders).not.toBeNull();
  expect(borders!.top).toBe("1px");
  expect(borders!.first).toBe("1px");
  expect(borders!.last).toBe("0px");
});

test("narrow viewports use the filter sheet with an explicit apply", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/search/?q=alpha");
  await expect(page.locator(".js-quick-search")).toBeVisible();
  await expect(page.locator(".js-filter-toggle")).toBeVisible();
  await expect(page.locator("#search-filters")).toBeHidden();

  await page.locator(".js-filter-toggle").click();
  await expect(page.locator("#search-filters")).toHaveClass(/is-open/);
  const filtered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=image"),
  );
  await page.locator('.nf-ftype:has(input[name="search_ftypes"][value="image"])').click();
  await page.locator(".js-search-apply-filters").click();
  await filtered;
  await expect(page).toHaveURL(/search_ftypes=image/);
  await expect(page.locator("#search-filters")).not.toHaveClass(/is-open/);
});

test("quick search inside a library carries the library and folder scope", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-context-repo");
  const otherId = await createRepo(state.baseURL, state.adminToken, "search-context-other");
  await uploadFile(state.baseURL, state.adminToken, repoId, "/", "contextonly.txt", "context");
  await uploadFile(state.baseURL, state.adminToken, otherId, "/", "contextonly.txt", "context");

  await page.goto(`/libraries/${repoId}/files/`);
  await page.locator(".js-quick-search").fill("contextonly");
  await page.locator(".js-quick-search").press("Enter");
  await page.waitForURL(/\/search\/\?/);
  const url = new URL(page.url());
  expect(url.searchParams.get("search_repo_id")).toBe(repoId);
  await expect(page.locator("#search-results li")).toHaveCount(1);
  await expect(page.getByText("search-context-repo").first()).toBeVisible();
});

test("result filename opens the file and the folder path opens the folder", async ({ page }) => {
  await page.goto("/search/?q=nested");
  const row = page.locator("#search-results li").first();
  const nameLink = row.locator("a.nf-srh-name");
  await expect(nameLink).toHaveText("nested.txt");
  const fileHref = await nameLink.getAttribute("href");
  expect(fileHref).toMatch(/\/libraries\/[^/]+\/files\/subdir\/nested\.txt$/);

  const crumbs = row.locator(".nf-srh-crumbs a");
  await expect(crumbs.last()).toHaveAttribute("href", /\/libraries\/[^/]+\/files\/subdir$/);
  await expect(crumbs.last()).toHaveText("subdir");

  const fileRes = await page.request.get(fileHref!);
  expect(fileRes.ok()).toBeTruthy();

  // The anchors navigate for real: the name opens the file preview, and the
  // parent segment opens the folder page.
  await nameLink.click();
  await expect(page).toHaveURL(/\/libraries\/[^/]+\/files\/subdir\/nested\.txt$/);
  await page.goBack();
  await expect(page.locator("#search-results li").first()).toBeVisible();
  await page.locator("#search-results li .nf-srh-crumbs a").last().click();
  await expect(page).toHaveURL(/\/libraries\/[^/]+\/files\/subdir$/);
});

test("numbered pages are real URLs and keep the filters", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-paging-repo");
  const files = Array.from({ length: 21 }, (_, i) => `pagedonly-${String(i + 1).padStart(2, "0")}.txt`);
  for (const name of files) {
    await uploadFile(state.baseURL, state.adminToken, repoId, "/", name, `content ${name}\n`);
  }

  await page.goto("/search/?q=pagedonly");
  const rows = page.locator("#search-results li");
  await expect(rows).toHaveCount(20);
  const pager = page.locator("#search-pager");
  await expect(pager).toBeVisible();
  await expect(pager).toContainText("1–20 of 21");

  const pagerGap = await page.evaluate(() => {
    const pagerNode = document.querySelector("#search-pager");
    const rows = document.querySelectorAll("#search-results li");
    if (!pagerNode || !rows.length) return null;
    return pagerNode.getBoundingClientRect().top - rows[rows.length - 1].getBoundingClientRect().bottom;
  });
  expect(pagerGap).not.toBeNull();
  expect(pagerGap!).toBeLessThanOrEqual(12);
  const second = pager.locator('a[href*="page=2"]').first();
  await expect(second).toHaveAttribute("href", /\?q=pagedonly&page=2$/);

  await second.click();
  await expect(page).toHaveURL(/\/search\/\?q=pagedonly&page=2$/);
  await expect(rows).toHaveCount(1);
  await expect(pager).toContainText("21–21 of 21");
  await expect(pager.locator('[aria-current="page"]')).toHaveText("2");

  // Filters are carried into every page link.
  await page.goto("/search/?q=pagedonly&search_ftypes=text");
  await expect(
    page.locator('#search-pager a[href*="page=2"]').first(),
  ).toHaveAttribute("href", /search_ftypes=text.*page=2/);

  // Changing a filter while on page 2 goes back to page 1 and drops `page`.
  await page.goto("/search/?q=pagedonly&page=2");
  await expect(rows).toHaveCount(1);
  const filtered = page.waitForResponse(
    (response) => response.url().includes("/api2/search/") && response.url().includes("search_ftypes=text"),
  );
  await page.locator('input[name="search_ftypes"][value="text"]').check({ force: true });
  await filtered;
  await expect(page).toHaveURL(/\/search\/\?q=pagedonly&search_ftypes=text$/);
  await expect(rows).toHaveCount(20);
  await expect(pager).toContainText("1–20 of 21");
});

test("returning from a file restores the same result page and scroll position", async ({ page }) => {
  const state = readState();
  const repoId = await createRepo(state.baseURL, state.adminToken, "search-scroll-repo");
  const files = Array.from({ length: 21 }, (_, i) => `scrollonly-${String(i + 1).padStart(2, "0")}.txt`);
  for (const name of files) {
    await uploadFile(state.baseURL, state.adminToken, repoId, "/", name, `content ${name}\n`);
  }

  await page.goto("/search/?q=scrollonly");
  const main = page.locator("main");
  await main.evaluate((el) => {
    el.scrollTop = 220;
  });
  await page.waitForTimeout(150);
  const before = await main.evaluate((el) => el.scrollTop);
  expect(before).toBeGreaterThan(0);

  // Click without Playwright's auto-scroll: a real user clicks a row that is
  // already visible, and the saved offset must be the one that gets restored.
  await page.evaluate(() => {
    (document.querySelectorAll("#search-results a.nf-srh-name")[1] as HTMLAnchorElement).click();
  });
  await expect(page).toHaveURL(/\/libraries\/[^/]+\/files\/scrollonly-02\.txt$/);
  await page.goBack();
  await expect(page).toHaveURL(/\/search\/\?q=scrollonly/);
  await expect(page.locator("#search-results li")).toHaveCount(20);
  const after = await main.evaluate((el) => el.scrollTop);
  expect(after).toBeGreaterThan(0);
  expect(Math.abs(after - before)).toBeLessThanOrEqual(5);
});
