import type { ErrorCategory, PikPakFileKind, PikPakOwnCopies, Preset, ToolId, TransferLogEntry } from "../ipc/contract";

/** What the "move the file to the Recycle Bin / Trash" action says. */
export interface TrashWords {
  menu: string;
  title: string;
  body: (title: string) => string;
  bulkBody: (first: string, count: number) => string;
  confirm: string;
  count: (count: number) => string;
  bulkFailed: (total: number, failed: number, message: string) => string;
  /** Notice: these side files could not be moved (file names only). */
  sideFilesFailed: (names: string[]) => string;
}

/**
 * Every visible string in the app goes through one of these. ja.ts and en.ts
 * both implement this shape so a missing translation is a compile error.
 */
export interface Translations {
  common: {
    add: string;
    close: string;
    cancel: string;
    /** The cancel button of a confirmation dialog (the other side of a destructive button). */
    dialogCancel: string;
    retry: string;
    saveAgain: string;
    stop: string;
    removeFromQueue: string;
    revealInFolder: string;
    settings: string;
    toggleThemeToLight: string;
    toggleThemeToDark: string;
    login: string;
    logout: string;
    delete: string;
    open: string;
    selected: (count: number) => string;
    clearSelection: string;
  };

  sidebar: {
    brand: string;
    addUrl: string;
    downloads: string;
    library: string;
    browser: string;
    settings: string;
  };

  downloads: {
    title: string;
    summary: (counts: { progressing: number; waiting: number; failed: number; done: number }) => string;
    emptyTitle: string;
    emptyBody: string;
    showDetails: string;
    copyUrl: string;
    removeFromList: string;
    stopCount: (count: number) => string;
    retryCount: (count: number) => string;
    removeCount: (count: number) => string;
    /** Selection menu / bar: remove only the completed rows of a selection that also holds others. */
    removeDoneCount: (count: number) => string;
    /** Accessible name of the "..." button at the right end of the head. */
    listActions: string;
    orderAdded: string;
    orderFinishedFirst: string;
    /** List menu: every completed row; count 0 gives the label without a number (the item is disabled). */
    removeAllDone: (count: number) => string;
    /** List menu: every failed row; count 0 gives the label without a number (the item is disabled). */
    retryAllFailed: (count: number) => string;
    removeFailed: (total: number, failed: number, message: string) => string;
    removedAlongside: (count: number) => string;
  };

  urlbar: {
    placeholder: string;
    qualityLabel: string;
    folderLabel: string;
    folderMenuHeading: string;
    folderMenuOther: string;
    folderOfMethod: (folder: string) => string;
    folderPickFailed: string;
    add: string;
  };

  presets: Record<Preset, string>;

  clipboard: {
    message: string;
    add: string;
    dismiss: string;
  };

  tools: {
    missingNotice: string;
    installAction: string;
    sectionTitle: string;
    names: Record<ToolId, string>;
    installed: (version: string) => string;
    updateAvailable: (version: string) => string;
    notInstalled: string;
    downloading: (percent: number | null) => string;
    installing: string;
    installButton: string;
    updateButton: string;
    allInstalled: string;
    installFailed: string;
  };

  queue: {
    queued: string;
    downloading: string;
    probing: string;
    pageSearch: string;
    postProcessing: string;
    canceled: string;
    done: string;
    commentsOnly: (count: number) => string;
    commentsOnlyUnsupported: string;
    skipped: (reason: string) => string;
    /**
     * The parts of a filter skip's reason (see skipReasonText in lib/jobNote.ts, which matches
     * the English texts of crates/core/src/executor.rs and fills these in).
     */
    skipReason: {
      /** Joins several reasons. */
      separator: string;
      /** "10 min": a duration that is a whole number of minutes. */
      minutes: (count: number) => string;
      /** "45 s": any other duration. */
      seconds: (count: number) => string;
      /** `duration` is the result of `minutes` or `seconds`. */
      shorterThan: (duration: string) => string;
      longerThan: (duration: string) => string;
      /** `date` is shown as the core wrote it. */
      publishedBefore: (date: string) => string;
      publishedAfter: (date: string) => string;
      /** The title has none of these words. */
      titleIncludesNone: (words: string[]) => string;
      titleIncludesExcluded: (text: string) => string;
      notVideo: string;
      liveOrUpcoming: string;
      alreadyDownloaded: string;
      matchFilter: string;
    };
    /** A page-image job saved some of its images but not all: the note after its done line. */
    imagesNotSaved: (failed: number, total: number) => string;
    /** The job was skipped because the video is already saved. */
    alreadySaved: string;
    /** "saved Nov 2": when the saved copy was made, in local time; the year only if it is not `now`'s. */
    savedOn: (unixSeconds: number, now: Date) => string;
    /** Only the library remembers the video: its file is gone from where it was saved. */
    fileMissing: string;
    listAdded: (count: number, total: number | null) => string;
    remaining: (clock: string) => string;
  };

  errors: Record<ErrorCategory, string>;

  pageMedia: {
    foundCount: (count: number) => string;
    choose: string;
    title: string;
    unknownLength: string;
    save: string;
  };

  detail: {
    quality: string;
    savedTo: string;
    errorText: string;
    copyText: string;
    copied: string;
  };

  player: {
    play: string;
    pip: string;
    pipExit: string;
    unsupported: string;
    openWith: string;
    missing: string;
  };

  library: {
    title: string;
    searchPlaceholder: string;
    emptyNoneYet: string;
    emptyNoResults: string;
    missingBadge: string;
    /** Label of a saved item's "..." button. */
    moreActions: string;
    open: string;
    openWith: string;
    rename: string;
    extractComments: string;
    extractCommentsCount: (count: number) => string;
    extractingComments: string;
    savedComments: (count: number) => string;
    addCommentsToFile: string;
    commentsConflictTitle: string;
    keepExistingComments: string;
    useNewComments: string;
    moreComments: string;
    commentsOldMeta: (count: number, date: string) => string;
    commentsNewMeta: (count: number) => string;
    commentsApplyRemaining: (count: number) => string;
    commentsDecide: string;
    commentsUrlTitle: string;
    commentsUrlBody: string;
    commentsUrlPlaceholder: string;
    commentsUrlInvalid: string;
    commentsExtract: string;
    /** Label of the rename field. */
    newName: string;
    nameEmpty: string;
    nameBadChars: string;
    /** Menu entry: erase the records, keep the file. */
    forget: string;
    forgetTitle: string;
    forgetBody: (title: string) => string;
    forgetBulkBody: (first: string, count: number) => string;
    forgetCount: (count: number) => string;
    forgetFailed: (total: number, failed: number, message: string) => string;
    forgetConfirm: string;
    /** Wording for moving the file to the Recycle Bin (Windows) or the Trash (macOS). */
    trash: Record<"windows" | "mac", TrashWords>;
    /** Notice: the records are gone but part of the traces could not be cleared. */
    tracesLeft: string;
    /** The row's error line when an action failed. */
    failed: (message: string) => string;
  };

  /**
   * Sources: lists and pages checked for new items, and the ways to register one. The rename
   * field, its short messages and the "..." label reuse the library's (`library.newName`,
   * `library.nameEmpty`, `library.rename`, `library.moreActions`, `library.failed`).
   */
  sources: {
    /** The destination's title and its sidebar label. */
    title: string;
    /** Under the title: the count and the newest last check (a time if today, else a date). */
    summary: (count: number, lastCheckedAt: number | null, now: Date) => string;
    checkAll: string;
    /** The URL field's placeholder and accessible name. */
    urlPlaceholder: string;
    register: string;
    /** The register button (and the other entry points') while the preview runs. */
    previewing: string;
    emptyBody: string;
    /** The line under the field when registering did not work. */
    registerFailed: {
      notAList: string;
      loginRequired: string;
      unsupported: string;
      other: (message: string) => string;
      alreadyRegistered: string;
    };
    /** The row's meta parts. */
    kindList: string;
    kindRule: string;
    destination: (folder: string) => string;
    account: (label: string) => string;
    /** The row's status line. */
    waiting: string;
    checking: string;
    neverChecked: string;
    /** "Nov 4 15:20" in local time; the year only if it is not `now`'s. */
    dateTime: (unixSeconds: number, now: Date) => string;
    checkedNew: (at: string, count: number) => string;
    checkedNone: (at: string) => string;
    checkedFailed: (at: string, reason: string) => string;
    checkNow: string;
    /** Menu entry and title of the destination and quality dialog. */
    options: string;
    optionsFolder: string;
    optionsFolderDefault: (folder: string) => string;
    optionsChangeFolder: string;
    optionsResetFolder: string;
    optionsQuality: string;
    optionsQualityDefault: (label: string) => string;
    optionsSave: string;
    deleteTitle: (name: string) => string;
    deleteBody: string;
    /** The question after a registration: what to do with the items there now. */
    firstCheckTitle: (kind: "list" | "rule", count: number) => string;
    firstCheckBody: (kind: "list" | "rule", name: string) => string;
    recordOnly: string;
    saveAll: string;
    /** The 集める tray's footer. */
    trayRegister: string;
    trayRegistered: string;
    trayNote: string;
    /** A list row in Downloads. */
    rowRegister: string;
    rowRegistered: string;
    /** Settings > General: automatic checks. */
    autoCheck: string;
    autoCheckOff: string;
    autoCheckHourly: string;
    autoCheckSixHours: string;
    autoCheckDaily: string;
    autoCheckNote: string;
  };

  methods: {
    title: string;
    summary: (rules: number, flows: number) => string;
    emptyBody: string;
    notRegistered: string;
    ruleKind: string;
    flowMeta: (steps: number, scopes: string) => string;
    destination: (folder: string) => string;
    defaultDestination: string;
    quality: (preset: string) => string;
    lastUsed: (date: string) => string;
    neverUsed: string;
    date: (unixSeconds: number, now: Date) => string;
    use: string;
    chooseFolder: string;
    options: string;
    optionsTitle: (name: string) => string;
    deleteTitle: (name: string) => string;
    deleteRuleBody: string;
    deleteFlowBody: string;
    ruleInUse: (source: string) => string;
  };

  settings: {
    title: string;
    generalSection: string;
    sitesSection: string;
    adBlockSection: string;
    toolsSection: string;
    updatesSection: string;
    language: string;
    languageJa: string;
    languageEn: string;
    theme: string;
    themeSystem: string;
    themeLight: string;
    themeDark: string;
    concurrency: string;
    clipboardBanner: string;
    collectIncludeAds: string;
    downloadFolder: string;
    changeDownloadFolder: string;
    keepSubtitleFiles: string;
    defaultPreset: string;
    avoidAv1: string;
    avoidAv1Hint: string;
  };

  notify: {
    /** The group heading in Settings > General. */
    heading: string;
    /** The master switch: off silences every notification below while keeping their values. */
    enabled: string;
    done: string;
    failed: string;
    found: string;
    note: string;
  };

  /** In-app updates: the dialog (launch check, 更新する) and Settings > アップデート. */
  updates: {
    /** The dialog's title while it offers the new version (also after a failed update). */
    title: string;
    /** The title once the download has started. */
    updatingTitle: string;
    /** "vidsdownloader 0.2.0". */
    newVersion: (version: string) => string;
    /** Right after newVersion, as context: 「（いまの版は 0.1.0）」. */
    runningVersion: (version: string) => string;
    notesHeading: string;
    skip: string;
    later: string;
    updateNow: string;
    /** Under the buttons while jobs download or post-process; `count` of them. */
    busy: (count: number) => string;
    progressLabel: string;
    downloading: string;
    /** Under the bar: what happens once the download is done. */
    afterDownload: string;
    /** The one line in the dialog when downloading or installing failed. */
    failed: (message: string) => string;
    /** Settings > アップデート. */
    currentVersion: string;
    check: string;
    checking: string;
    /** `at` is the time of the check ("11月4日 18:40"). */
    upToDate: (at: string) => string;
    checkedAt: (unixSeconds: number, now: Date) => string;
    found: (version: string) => string;
    install: string;
    skipped: (version: string) => string;
    unskip: string;
    checkFailed: (message: string) => string;
  };

  browser: {
    back: string;
    forward: string;
    reload: string;
    siteList: string;
    address: string;
    addressPlaceholder: string;
    addPage: string;
    pageAdded: string;
    collect: string;
    flowRecord: string;
    flowRecordStop: string;
    flowRecording: (steps: number) => string;
    savedFlows: string;
    savedFlowSteps: (steps: number) => string;
    useSavedFlow: string;
    learnedFlow: string;
    flowStep: (label: string) => string;
    flowScopeThis: string;
    flowScopeRow: (count?: number) => string;
    flowScopeAll: (count?: number) => string;
    flowReplay: string;
    flowReplaying: string;
    flowProgress: (done: number, total: number) => string;
    flowCapped: string;
    flowResults: (count: number) => string;
    flowNoMedia: string;
    /** A replay result whose page an earlier result already has. */
    flowDuplicatePage: string;
    /** A result page whose videos yt-dlp is listing. */
    flowListing: string;
    /** The replays are done; this many result pages are still being listed. */
    flowListingLeft: (count: number) => string;
    /** A result page yt-dlp cannot list: the page itself is queued. */
    flowNotList: string;
    /** The videos a listed result page holds (its toggle). */
    flowVideoCount: (count: number) => string;
    flowName: string;
    flowSave: string;
    flowSaved: string;
    flowStored: string;
    flowNameEmpty: string;
    flowMismatch: (label: string) => string;
    flowRecordAgain: string;
    foundLabel: string;
    all: string;
    selectedOfTotal: (selected: number, total: number) => string;
    /** The tray's line while the page is being scrolled, with the number of items found so far. */
    scrollRunning: (count: number) => string;
    /** The line once the end of the page was reached. */
    scrollEnd: (count: number) => string;
    /** The line after the user (or a page change) stopped the run. */
    scrollStopped: (count: number) => string;
    /** The line once the most items a session keeps were found; it has no button. */
    scrollCap: string;
    adsExcluded: (count: number) => string;
    collectStop: string;
    /** The button after the end of the page was reached: scroll the page again. */
    collectAgain: string;
    /** The button after a stop: go on from where it stopped. */
    collectContinue: string;
    groupOption: (shape: string, count: number) => string;
    /** The group of the page's own images: the group select's option and the grid's heading. */
    imagesGroup: (count: number) => string;
    playedGroup: (count: number) => string;
    reloadFind: string;
    reloadFinding: string;
    reloadFound: (count: number) => string;
    reloadFoundNone: string;
    /** The checkbox label of one page image, by its number on the page. */
    imageLabel: (index: number) => string;
    /** The collapsed toggle of the best-ranked link group under the images. */
    otherLinks: (count: number) => string;
    collectEmpty: string;
    playedEmpty: string;
    /** The tray's button (and the pressed head button's name): pick a video or item by pressing it in the page. */
    pickButton: string;
    /** Under the empty-state line: the way out. */
    pickEmptyHint: string;
    /** The banner while pick mode is on. */
    pickActive: string;
    /** The banner's button that ends pick mode. */
    pickCancel: string;
    /** The banner while a pressed video's stream is being looked for. */
    pickFinding: string;
    /** The label the mock page draws on the card the picker points at (the real page draws its own). */
    pickLabel: (shape: string, count: number) => string;
    /** Before the shape of the link that was pressed. */
    pickedLead: string;
    /** The button that collects every link of the pressed link's shape. */
    pickAll: (count: number) => string;
    /** The button that collects only the pressed link. */
    pickOnly: string;
    /** The line when no new stream showed for a pressed video. */
    pickNotFound: string;
    /** The tray's filter and sort: the head button's name, the popover's labels and the sort orders. */
    filterButton: string;
    filterSort: string;
    sortPage: string;
    sortNewest: string;
    sortOldest: string;
    sortLongest: string;
    sortShortest: string;
    filterLength: string;
    filterMin: string;
    filterMax: string;
    filterMinutes: string;
    filterUploader: string;
    uploadersMore: (count: number) => string;
    uploadersLess: string;
    filterDate: string;
    filterDateFrom: string;
    filterDateTo: string;
    filterClear: string;
    /** "n of m": the items shown out of the items found. */
    filterCount: (shown: number, total: number) => string;
    /** The count's tooltip: items left out only because yt-dlp did not say what a condition needs. */
    filterNoInfo: (count: number) => string;
    filterNoMatch: string;
    /** The condition chips under the head, each with a button that removes it. */
    chipLength: (min: string, max: string) => string;
    chipUploaders: (first: string, others: number) => string;
    chipFrom: (date: string) => string;
    chipTo: (date: string) => string;
    chipRange: (from: string, to: string) => string;
    chipRemove: string;
    /** The line while found items are being looked up with yt-dlp, and an item's own line before its turn. */
    probing: (done: number, total: number) => string;
    probingItem: string;
    addCollected: (count: number) => string;
    collectedAdded: string;
    saveRule: string;
    ruleName: string;
    matchPattern: string;
    save: string;
    ruleSaved: string;
    closeCollect: string;
    xCollectWarning: string;
    collectFailed: (message: string) => string;
    revealItem: string;
    revealGone: string;
    loginAbsent: string;
    /** The login key's label with the account's name, shown when a site has several accounts. */
    chipWithAccount: (state: string, account: string) => string;
    /** The toolbar's page actions, inside the address field. */
    copyLink: string;
    /** The copy button's name (and tooltip) for a moment after the link was copied. */
    linkCopied: string;
    savePage: string;
    unsavePage: string;
    openExternal: string;
    /** The start page's heading above the list of saved pages, and the name of each row's "..." menu. */
    savedPages: string;
    savedMenu: string;
    loginBanner: (site: string) => string;
    loginCancel: string;
    loginDone: string;
    startTitle: string;
    /** Start page login info for a site; the date is MM/DD or null. */
    siteLoginPresent: (date: string | null) => string;
    addSite: string;
    pagePlaceholder: string;
    invalidUrl: string;
    failed: (message: string) => string;
  };

  sites: {
    lead: string;
    methodLabel: string;
    inApp: string;
    firefox: (profile: string) => string;
    cookiesTxt: string;
    cookiesTxtPick: string;
    changeFile: string;
    statusCookies: (count: number, date: string | null) => string;
    statusNone: string;
    statusFirefox: string;
    statusFile: (name: string, date: string | null) => string;
    addAccount: string;
    accountName: (n: number) => string;
    selectAccount: (label: string) => string;
    addSiteTitle: string;
    addSitePlaceholder: string;
    addSiteButton: string;
    addSiteNote: string;
    failed: (message: string) => string;
    /** Label of a site row's trash button. */
    deleteSite: (name: string) => string;
    deleteSiteMenu: string;
    deleteConfirmTitle: (name: string) => string;
    deleteConfirmBody: (accounts: number) => string;
  };

  /** The box in a newly added site's row: what yt-dlp makes of the URL that was added. */
  siteReport: {
    heading: string;
    probing: string;
    list: (count: number) => string;
    noLoginNeeded: string;
    /** The login line of a list or video that was read while logged in. */
    loginUsed: string;
    videosSupported: string;
    videosUnknown: string;
    registerSource: string;
    registeredNow: string;
    registeredAlready: string;
    openInBrowser: string;
    video: string;
    addToDownloads: string;
    addedToDownloads: string;
    loginRequired: string;
    loginThenRetry: string;
    recheck: string;
    unsupported: string;
    unsupportedHint: string;
    openAndCollect: string;
    /** `reason` is the text of the failure's category. */
    failed: (reason: string) => string;
  };

  /** Importing logins from Firefox: the browser start page's one-time offer and Settings > Sites. */
  importLogins: {
    offerTitle: string;
    offerBody: string;
    /** Accessible name of the profile select. */
    profileLabel: string;
    /** An option of the profile select; also the text shown when Firefox has one profile only. */
    profileOption: (name: string) => string;
    importButton: string;
    importing: string;
    notNow: string;
    close: string;
    /** The result line: sites filled, and sites left alone because they were already signed in. */
    result: (imported: number, alreadySignedIn: number) => string;
    blockTitle: string;
    blockLead: string;
  };

  /** Settings > Ad blocking. */
  adBlock: {
    lead: string;
    /** Label of a site's switch. */
    siteSwitch: (name: string) => string;
    note: string;
  };

  /** PikPak shares: the file picker, its settings, the waiting row and the download record. */
  pikpak: {
    /** The picker's title when the share has no name, and the Settings section's name. */
    defaultName: string;
    section: string;
    /** The browser toolbar's button on a share page. */
    openFromShare: string;
    videos: string;
    images: string;
    others: string;
    all: string;
    /** The header's line; kinds with no files are left out. */
    videoCount: (count: number) => string;
    imageCount: (count: number) => string;
    otherCount: (count: number) => string;
    listing: (done: number, found: number) => string;
    search: string;
    kindFilter: string;
    viewSwitch: string;
    viewPictures: string;
    viewList: string;
    focusedFolder: string;
    showWholeShare: string;
    groupMeta: (count: number, size: string) => string;
    /** Accessible name of a folder's checkbox. */
    selectFolder: (path: string) => string;
    kindName: Record<PikPakFileKind, string>;
    saved: string;
    enlarge: string;
    enlargeName: (name: string) => string;
    previous: string;
    next: string;
    selectFile: string;
    /** `size` is null while nothing is selected. */
    selected: (count: number, size: string | null) => string;
    selectedHidden: (count: number) => string;
    destination: string;
    /** The row above the files: `selectAll` for one group, `selectAllFolders` for several. */
    selectAll: string;
    selectAllFolders: string;
    download: (count: number) => string;
    queueFailed: (message: string) => string;
    loading: string;
    passCodeLabel: string;
    passCodeOpen: string;
    passCodeWrong: string;
    unavailableTitle: string;
    unavailableBody: string;
    networkTitle: string;
    otherTitle: string;
    tryAgain: string;
    partial: string;
    emptyShare: string;
    emptyFolder: string;
    noMatch: string;
    clearFilter: string;
    loginNotice: string;
    loginButton: string;
    loginBanner: (account: string) => string;
    loginSaving: (account: string) => string;
    loginAdded: (account: string) => string;
    addNext: string;
    loginMissing: string;
    loginKnown: string;
    /**
     * A download waiting for PikPak's limit to reset. `day` is null today, "tomorrow", or the
     * date ("MM/DD") for a later day.
     */
    limitWait: (time: string, day: string | null) => string;
    /** The reason after "waiting for its turn" once the limit is back. */
    limitReset: string;
    /** A download waiting to try again by itself; 0 seconds reads "any moment now". */
    retryWait: (count: number, seconds: number) => string;
    /** The wait is over; it goes on when a running file leaves its place. Ends in the separator. */
    retryTurn: (count: number) => string;
    /** The reason after either line when the server gave no status. */
    retryNetwork: string;
    retryDriveFull: string;
    retryError: string;
    retryBusy: string;
    /** An error PikPak has no name for here, with what it sent. */
    refused: (reason: string) => string;
    noLink: string;
    record: {
      title: string;
      time: string;
      event: string;
      saved: string;
      speed: string;
      /** The line over the table; `speed` is null before anything was received. */
      summary: (retries: number, linkRefreshes: number, speed: string | null) => string;
      kinds: Record<TransferLogEntry["kind"], string>;
      copy: string;
    };
    settings: {
      parallelFiles: string;
      connectionsPerFile: string;
      connectionsNote: (total: number) => string;
      ownCopies: string;
      ownCopiesOptions: Record<PikPakOwnCopies, string>;
      ownCopiesNote: string;
      account: string;
      signedIn: string;
      signedOut: string;
      /** The mark on the account downloads use now. */
      inUse: string;
      leftToday: (amount: string) => string;
      leftThisMonth: (amount: string) => string;
      drive: (amount: string) => string;
      /** "left of limit", e.g. "18.2 GB / 20 GB". */
      leftOf: (left: string, limit: string) => string;
      moveUp: (label: string) => string;
      moveDown: (label: string) => string;
      accountMenu: (label: string) => string;
      removeTitle: (label: string) => string;
      removeBody: string;
      orderNote: string;
    };
  };
}
