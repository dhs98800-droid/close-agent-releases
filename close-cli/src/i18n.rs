//! v3.2 CLI/TUI localisation (nine locales, en fallback, CJK guard friendly).
//!
//! The GUI catalogue lives in close-gui/web/i18n-*.js (1646 base keys + core
//! slices). This module is the terminal half: the strings the TUI prints in its
//! chrome (plan strip, receipts, ask/approval cards, picker/settings hints) and
//! the CLI refusal hint. It shares the same locale codes as the GUI manifest so
//! `CLOSE_LANG` and the Settings language selector agree.
//!
//! Resolution order: `CLOSE_LANG` (explicit override, e.g. `ja`) → `LC_ALL` →
//! `LC_MESSAGES` → `LANG` → `en`. Region/encoding suffixes are stripped
//! (`zh_CN.UTF-8` → zh, `pt-BR` → pt). Unknown or C/POSIX locales fall back to
//! English, which is also what untranslated tool-row templates use.

#![allow(clippy::manual_range_contains)]

/// The nine UI locales, in the same order as close-gui/i18n.manifest.json.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Lang {
    En,
    Zh,
    Ja,
    Ko,
    De,
    Fr,
    Es,
    Pt,
    Ru,
}

impl Lang {
    pub const ALL: [Lang; 9] = [
        Lang::En,
        Lang::Zh,
        Lang::Ja,
        Lang::Ko,
        Lang::De,
        Lang::Fr,
        Lang::Es,
        Lang::Pt,
        Lang::Ru,
    ];

    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Zh => "zh",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::De => "de",
            Lang::Fr => "fr",
            Lang::Es => "es",
            Lang::Pt => "pt",
            Lang::Ru => "ru",
        }
    }

    pub fn from_code(code: &str) -> Option<Lang> {
        let head = code
            .trim()
            .to_lowercase()
            .replace('_', "-")
            .split(['-', '.', '@'])
            .next()
            .unwrap_or("")
            .to_string();
        Lang::ALL.iter().copied().find(|l| l.code() == head)
    }

    /// Parse an environment locale (`zh_CN.UTF-8`, `ja_JP`, `C.POSIX`, `en-US`).
    /// `C`, `POSIX` and unknown values map to English.
    pub fn parse_locale(raw: &str) -> Lang {
        Lang::from_code(raw).unwrap_or(Lang::En)
    }

    /// True for locales whose script is CJK. Used by the i18n gate to assert
    /// that non-CJK locales carry no CJK literals and CJK locales really do.
    pub fn is_cjk(self) -> bool {
        matches!(self, Lang::Zh | Lang::Ja | Lang::Ko)
    }

    /// Locale index into `Entry::v` (en, zh, ja, ko, de, fr, es, pt, ru).
    pub fn index(self) -> usize {
        match self {
            Lang::En => 0,
            Lang::Zh => 1,
            Lang::Ja => 2,
            Lang::Ko => 3,
            Lang::De => 4,
            Lang::Fr => 5,
            Lang::Es => 6,
            Lang::Pt => 7,
            Lang::Ru => 8,
        }
    }

    /// The tool-row template table to read (close-core/data/tool-text.json).
    /// zh has a full table; every other language currently uses the English
    /// table so a tool row never falls back to Chinese in a non-zh UI.
    pub fn tool_table(self) -> &'static str {
        if self == Lang::Zh {
            "zh"
        } else {
            "en"
        }
    }
}

/// Detect the preferred locale from the environment.
///
/// `CLOSE_LANG` wins whenever it is set (even to `en`); otherwise the POSIX
/// locale variables are consulted in precedence order.
pub fn detect() -> Lang {
    if let Ok(v) = std::env::var("CLOSE_LANG") {
        if !v.trim().is_empty() {
            return Lang::parse_locale(&v);
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return Lang::parse_locale(&v);
            }
        }
    }
    Lang::En
}

/// Same as `detect` but with an injectable lookup, for tests and for callers
/// that already read the environment.
pub fn detect_with<F: Fn(&str) -> Option<String>>(get: F) -> Lang {
    if let Some(v) = get("CLOSE_LANG") {
        if !v.trim().is_empty() {
            return Lang::parse_locale(&v);
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Some(v) = get(key) {
            if !v.trim().is_empty() {
                return Lang::parse_locale(&v);
            }
        }
    }
    Lang::En
}

/// One localised message. Column order is fixed: en, zh, ja, ko, de, fr, es, pt, ru.
pub struct Entry {
    pub key: &'static str,
    pub v: [&'static str; 9],
}

macro_rules! entry {
    ($key:literal, $en:literal, $zh:literal, $ja:literal, $ko:literal, $de:literal, $fr:literal, $es:literal, $pt:literal, $ru:literal) => {
        Entry {
            key: $key,
            v: [$en, $zh, $ja, $ko, $de, $fr, $es, $pt, $ru],
        }
    };
}

/// Every localised terminal/CLI string. Every zh cell carries a real Chinese
/// translation (the pre-4.0 zh=English leftovers were filled in), so the
/// default `App` construction renders Chinese frames.
pub static TABLE: &[Entry] = &[
    // ---- CLI refusal (bare `close` without a TTY) ----
    entry!(
        "cli.noSubcommand",
        "close: no subcommand",
        "close: 未指定子命令",
        "close: サブコマンドがありません",
        "close: 하위 명령이 없습니다",
        "close: kein Unterbefehl",
        "close : aucune sous-commande",
        "close: falta el subcomando",
        "close: nenhum subcomando",
        "close: не указана подкоманда"
    ),
    entry!(
        "cli.helpHint",
        "close --help            list every command",
        "close --help            列出全部命令",
        "close --help            すべてのコマンドを表示",
        "close --help            모든 명령 보기",
        "close --help            alle Befehle auflisten",
        "close --help            afficher toutes les commandes",
        "close --help            listar todos los comandos",
        "close --help            listar todos os comandos",
        "close --help            список всех команд"
    ),
    entry!(
        "cli.tuiHint",
        "run `close` in a terminal for the interactive interface",
        "在终端中运行 `close` 进入交互界面",
        "端末で `close` を実行すると対話インターフェースが開きます",
        "터미널에서 `close`를 실행하면 대화형 인터페이스가 열립니다",
        "`close` in einem Terminal ausführen für die interaktive Oberfläche",
        "exécutez `close` dans un terminal pour l'interface interactive",
        "ejecuta `close` en una terminal para la interfaz interactiva",
        "execute `close` em um terminal para a interface interativa",
        "запустите `close` в терминале для интерактивного интерфейса"
    ),
    // ---- TUI: plan strip & diff ----
    entry!(
        "tui.plan",
        "Plan",
        "计划",
        "計画",
        "계획",
        "Plan",
        "Plan",
        "Plan",
        "Plano",
        "План"
    ),
    entry!(
        "tui.plan.expand",
        " · Enter to expand",
        " · Enter 展开",
        " · Enter で展開",
        " · Enter로 펼치기",
        " · Enter zum Aufklappen",
        " · Entrée pour développer",
        " · Enter para expandir",
        " · Enter para expandir",
        " · Enter — развернуть"
    ),
    entry!(
        "tui.plan.collapse",
        " · Enter to collapse",
        " · Enter 收起",
        " · Enter で折りたたむ",
        " · Enter로 접기",
        " · Enter zum Einklappen",
        " · Entrée pour replier",
        " · Enter para contraer",
        " · Enter para recolher",
        " · Enter — свернуть"
    ),
    entry!(
        "tui.plan.more",
        "… {n} more",
        "… 还有 {n} 项",
        "… 他 {n} 件",
        "… 외 {n}개",
        "… {n} weitere",
        "… {n} de plus",
        "… {n} más",
        "… mais {n}",
        "… ещё {n}"
    ),
    entry!(
        "tui.diff.more",
        "… {n} more lines",
        "… 还有 {n} 行",
        "… 他 {n} 行",
        "… 외 {n}줄",
        "… {n} weitere Zeilen",
        "… {n} lignes de plus",
        "… {n} líneas más",
        "… mais {n} linhas",
        "… ещё {n} строк"
    ),
    // ---- TUI: run receipts (same semantics as tool-text.json sum.*/dur.*) ----
    entry!(
        "sum.think",
        "{n} thoughts",
        "思考 {n} 次",
        "思考 {n} 回",
        "생각 {n}회",
        "{n} Gedanken",
        "{n} réflexions",
        "{n} pensamientos",
        "{n} pensamentos",
        "размышлений: {n}"
    ),
    entry!(
        "sum.run",
        "ran {n} commands",
        "执行 {n} 条命令",
        "{n} 件のコマンドを実行",
        "명령 {n}개 실행",
        "{n} Befehle ausgeführt",
        "{n} commandes exécutées",
        "{n} comandos ejecutados",
        "{n} comandos executados",
        "выполнено команд: {n}"
    ),
    entry!(
        "sum.read",
        "viewed {n} files",
        "查看 {n} 个文件",
        "{n} 件のファイルを表示",
        "파일 {n}개 조회",
        "{n} Dateien angesehen",
        "{n} fichiers consultés",
        "{n} archivos vistos",
        "{n} arquivos vistos",
        "просмотрено файлов: {n}"
    ),
    entry!(
        "sum.write",
        "edited {n} files",
        "编辑 {n} 个文件",
        "{n} 件のファイルを編集",
        "파일 {n}개 편집",
        "{n} Dateien bearbeitet",
        "{n} fichiers modifiés",
        "{n} archivos editados",
        "{n} arquivos editados",
        "изменено файлов: {n}"
    ),
    entry!(
        "sum.search",
        "{n} searches",
        "搜索 {n} 次",
        "検索 {n} 回",
        "검색 {n}회",
        "{n} Suchen",
        "{n} recherches",
        "{n} búsquedas",
        "{n} buscas",
        "поисков: {n}"
    ),
    entry!(
        "sum.other",
        "{n} other",
        "其他 {n} 项",
        "その他 {n} 件",
        "기타 {n}개",
        "{n} sonstige",
        "{n} autres",
        "{n} otros",
        "{n} outros",
        "прочее: {n}"
    ),
    entry!(
        "sum.join",
        ", ",
        "，",
        "、",
        ", ",
        ", ",
        ", ",
        ", ",
        ", ",
        ", "
    ),
    entry!(
        "dur.sec",
        "{s}s",
        "{s} 秒",
        "{s} 秒",
        "{s}초",
        "{s}s",
        "{s}s",
        "{s}s",
        "{s}s",
        "{s} с"
    ),
    entry!(
        "dur.min",
        "{m}m {s}s",
        "{m} 分 {s} 秒",
        "{m} 分 {s} 秒",
        "{m}분 {s}초",
        "{m}m {s}s",
        "{m} min {s} s",
        "{m} min {s} s",
        "{m} min {s} s",
        "{m} мин {s} с"
    ),
    entry!(
        "turn.total",
        "{d} total",
        "共执行 {d}",
        "合計 {d}",
        "총 {d}",
        "insgesamt {d}",
        "total {d}",
        "total {d}",
        "total {d}",
        "всего {d}"
    ),
    // ---- TUI: status & footer ----
    entry!(
        "tui.status.stopped",
        "Stopped",
        "已停止",
        "停止しました",
        "중지됨",
        "Gestoppt",
        "Arrêté",
        "Detenido",
        "Parado",
        "Остановлено"
    ),
    entry!(
        "tui.status.responding",
        "Responding",
        "响应中",
        "応答中",
        "응답 중",
        "Antwortet",
        "Réponse",
        "Respondiendo",
        "Respondendo",
        "Отвечает"
    ),
    entry!(
        "tui.status.working",
        "Working",
        "处理中",
        "処理中",
        "작업 중",
        "Arbeitet",
        "En cours",
        "Trabajando",
        "Trabalhando",
        "Работает"
    ),
    entry!(
        "tui.ready.hint",
        "press i to type",
        "按 i 开始输入",
        "i を押して入力",
        "i를 눌러 입력",
        "i drücken zum Tippen",
        "appuyez sur i pour saisir",
        "pulsa i para escribir",
        "pressione i para digitar",
        "нажмите i для ввода"
    ),
    entry!(
        "tui.receipt.expand",
        "  Space expand",
        "  Space 展开",
        "  Space で展開",
        "  Space 펼치기",
        "  Leertaste aufklappen",
        "  Espace développer",
        "  Espacio expandir",
        "  Espaço expandir",
        "  Пробел развернуть"
    ),
    entry!(
        "tui.footer.filter.clear",
        "  Esc clear",
        "  Esc 清除",
        "  Esc クリア",
        "  Esc 지우기",
        "  Esc leeren",
        "  Échap effacer",
        "  Esc limpiar",
        "  Esc limpar",
        "  Esc очистить"
    ),
    // ---- TUI: ask / approval cards ----
    entry!(
        "tui.ask.header",
        "Question 1/1",
        "问题 1/1",
        "質問 1/1",
        "질문 1/1",
        "Frage 1/1",
        "Question 1/1",
        "Pregunta 1/1",
        "Pergunta 1/1",
        "Вопрос 1/1"
    ),
    entry!(
        "tui.ask.unanswered",
        " (1 unanswered)", "（1 个未回答）", "（未回答 1 件）", " (1개 미응답)", " (1 unbeantwortet)", " (1 sans réponse)", " (1 sin responder)", " (1 sem resposta)", " (1 без ответа)"),
    entry!(
        "tui.ask.type",
        "Type your answer",
        "输入你的回答",
        "回答を入力",
        "답변을 입력하세요",
        "Antwort eingeben",
        "Saisissez votre réponse",
        "Escribe tu respuesta",
        "Digite sua resposta",
        "Введите ответ"
    ),
    entry!(
        "tui.ask.hint.free",
        "  Enter submit answer · Ctrl+C interrupt",
        "  Enter 提交回答 · Ctrl+C 中断",
        "  Enter で回答を送信 · Ctrl+C で中断",
        "  Enter 답변 제출 · Ctrl+C 중단",
        "  Enter Antwort senden · Ctrl+C abbrechen",
        "  Entrée envoyer la réponse · Ctrl+C interrompre",
        "  Enter enviar respuesta · Ctrl+C interrumpir",
        "  Enter enviar resposta · Ctrl+C interromper",
        "  Enter отправить ответ · Ctrl+C прервать"
    ),
    entry!(
        "tui.ask.hint.options",
        "  Enter submit answer · ↑ ↓ choose · Esc interrupt",
        "  Enter 提交回答 · ↑ ↓ 选择 · Esc 中断",
        "  Enter で回答を送信 · ↑ ↓ 選択 · Esc 中断",
        "  Enter 답변 제출 · ↑ ↓ 선택 · Esc 중단",
        "  Enter Antwort senden · ↑ ↓ wählen · Esc abbrechen",
        "  Entrée envoyer la réponse · ↑ ↓ choisir · Échap interrompre",
        "  Enter enviar respuesta · ↑ ↓ elegir · Esc interrumpir",
        "  Enter enviar resposta · ↑ ↓ escolher · Esc interromper",
        "  Enter отправить ответ · ↑ ↓ выбрать · Esc прервать"
    ),
    entry!(
        "tui.approval.title",
        "Approval needed",
        "等待你的确认",
        "承認が必要です",
        "승인 필요",
        "Genehmigung erforderlich",
        "Approbation requise",
        "Se necesita aprobación",
        "Aprovação necessária",
        "Требуется одобрение"
    ),
    entry!(
        "tui.approval.tool",
        "  tool  ",
        "  工具  ",
        "  ツール  ",
        "  도구  ",
        "  Werkzeug  ",
        "  outil  ",
        "  herramienta  ",
        "  ferramenta  ",
        "  инструмент  "
    ),
    entry!(
        "tui.approval.hint",
        "  y approve · n deny · Esc deny · Ctrl+C cancel the turn",
        "  y 允许 · n 拒绝 · Esc 拒绝 · Ctrl+C 取消本轮",
        "  y 許可 · n 拒否 · Esc 拒否 · Ctrl+C でターン取消",
        "  y 허용 · n 거부 · Esc 거부 · Ctrl+C 턴 취소",
        "  y erlauben · n ablehnen · Esc ablehnen · Ctrl+C Durchlauf abbrechen",
        "  y approuver · n refuser · Échap refuser · Ctrl+C annuler le tour",
        "  y permitir · n denegar · Esc denegar · Ctrl+C cancelar el turno",
        "  y permitir · n negar · Esc negar · Ctrl+C cancelar o turno",
        "  y разрешить · n отклонить · Esc отклонить · Ctrl+C отменить ход"
    ),
    entry!(
        "tui.approval.approved_running",
        "Allowed — running…",
        "已允许 · 正在执行…",
        "許可済み — 実行中…",
        "허용됨 — 실행 중…",
        "Erlaubt — läuft…",
        "Autorisé — exécution…",
        "Permitido — ejecutando…",
        "Permitido — executando…",
        "Разрешено — выполняется…"
    ),
    entry!(
        "tui.approval.denied_now",
        "Denied · the model has been told",
        "已拒绝 · 已通知模型",
        "拒否しました · モデルに通知済み",
        "거부됨 · 모델에 알림",
        "Abgelehnt · das Modell wurde informiert",
        "Refusé · le modèle a été prévenu",
        "Denegado · se avisó al modelo",
        "Negado · o modelo foi avisado",
        "Отклонено · модель уведомлена"
    ),
    entry!(
        "tui.approval.cancelled",
        "Cancelled",
        "已取消",
        "キャンセル済み",
        "취소됨",
        "Abgebrochen",
        "Annulé",
        "Cancelado",
        "Cancelado",
        "Отменено"
    ),
    entry!(
        "tui.approval.timeout",
        "Timed out",
        "已超时",
        "タイムアウト",
        "시간 초과",
        "Zeitüberschreitung",
        "Délai dépassé",
        "Tiempo agotado",
        "Tempo esgotado",
        "Время истекло"
    ),
    entry!(
        "tui.approval.unavailable",
        "No interface to ask — denied",
        "没有界面可以询问，已拒绝",
        "確認できる画面がないため拒否しました",
        "물어볼 인터페이스가 없어 거부됨",
        "Keine Oberfläche für Rückfrage — abgelehnt",
        "Aucune interface pour demander — refusé",
        "Sin interfaz para preguntar — denegado",
        "Sem interface para perguntar — negado",
        "Нет интерфейса для запроса — отклонено"
    ),
    // ---- TUI: help / picker / settings ----
    entry!(
        "tui.help.keys",
        "Keys",
        "按键",
        "キー",
        "키",
        "Tasten",
        "Touches",
        "Teclas",
        "Teclas",
        "Клавиши"
    ),
    entry!(
        "tui.help.commands",
        "Commands",
        "命令",
        "コマンド",
        "명령",
        "Befehle",
        "Commandes",
        "Comandos",
        "Comandos",
        "Команды"
    ),
    entry!(
        "tui.picker.title",
        "Conversations",
        "会话列表",
        "会話",
        "대화",
        "Gespräche",
        "Conversations",
        "Conversaciones",
        "Conversas",
        "Разговоры"
    ),
    entry!(
        "tui.picker.empty",
        "  no conversations yet",
        "  还没有会话",
        "  会話はまだありません",
        "  아직 대화가 없습니다",
        "  noch keine Gespräche",
        "  aucune conversation pour l'instant",
        "  aún no hay conversaciones",
        "  ainda não há conversas",
        "  разговоров пока нет"
    ),
    entry!(
        "tui.picker.hint",
        "  Enter open · n new · d delete · Esc close",
        "  Enter 打开 · n 新建 · d 删除 · Esc 关闭",
        "  Enter 開く · n 新規 · d 削除 · Esc 閉じる",
        "  Enter 열기 · n 새로 만들기 · d 삭제 · Esc 닫기",
        "  Enter öffnen · n neu · d löschen · Esc schließen",
        "  Entrée ouvrir · n nouvelle · d supprimer · Échap fermer",
        "  Enter abrir · n nueva · d eliminar · Esc cerrar",
        "  Enter abrir · n nova · d excluir · Esc fechar",
        "  Enter открыть · n создать · d удалить · Esc закрыть"
    ),
    entry!(
        "tui.picker.confirm_delete",
        "  press d again to delete '{t}'",
        "  再按一次 d 删除「{t}」",
        "  もう一度 d を押して「{t}」を削除",
        "  d를 한 번 더 눌러 '{t}' 삭제",
        "  d erneut drücken, um '{t}' zu löschen",
        "  appuyez encore sur d pour supprimer '{t}'",
        "  pulsa d de nuevo para eliminar '{t}'",
        "  pressione d novamente para excluir '{t}'",
        "  нажмите d ещё раз, чтобы удалить '{t}'"
    ),
    entry!(
        "tui.settings.title",
        "Settings",
        "设置",
        "設定",
        "설정",
        "Einstellungen",
        "Paramètres",
        "Ajustes",
        "Configurações",
        "Настройки"
    ),
    entry!(
        "tui.settings.hint",
        "  Enter change · Esc close · providers & allowlists: change in the app",
        "  Enter 修改 · Esc 关闭 · 提供者与允许列表请在应用中修改",
        "  Enter 変更 · Esc 閉じる · プロバイダーと許可リストはアプリで変更",
        "  Enter 변경 · Esc 닫기 · 공급자와 허용 목록은 앱에서 변경",
        "  Enter ändern · Esc schließen · Anbieter & Allowlists: in der App ändern",
        "  Entrée modifier · Échap fermer · fournisseurs et listes d'autorisation : dans l'application",
        "  Enter cambiar · Esc cerrar · proveedores y listas de permitidos: en la app",
        "  Enter alterar · Esc fechar · provedores e listas de permissão: no app",
        "  Enter изменить · Esc закрыть · провайдеры и списки разрешений: в приложении"
    ),
    // ---- TUI: automation panel ----
    entry!(
        "auto.title",
        "Automation",
        "自动化",
        "自動化",
        "자동화",
        "Automatisierung",
        "Automatisation",
        "Automatización",
        "Automação",
        "Автоматизация"
    ),
    entry!(
        "auto.empty",
        "  no schedules, goals, team tasks, workflows or webhook rules yet",
        "  还没有定时任务、目标、团队任务、工作流或 webhook 规则",
        "  スケジュール、目標、チームタスク、ワークフロー、Webhook ルールはまだありません",
        "  아직 일정, 목표, 팀 작업, 워크플로, 웹훅 규칙이 없습니다",
        "  noch keine Zeitpläne, Ziele, Teamaufgaben, Workflows oder Webhook-Regeln",
        "  aucune planification, objectif, tâche d'équipe, workflow ou règle webhook pour l'instant",
        "  aún no hay programaciones, objetivos, tareas de equipo, flujos de trabajo ni reglas webhook",
        "  ainda não há agendamentos, metas, tarefas de equipe, fluxos de trabalho ou regras de webhook",
        "  пока нет расписаний, целей, командных задач, workflow или правил webhook"
    ),
    entry!(
        "auto.confirmDelete",
        "  Press d again to delete · Esc cancel",
        "  再按一次 d 删除 · Esc 取消",
        "  もう一度 d を押して削除 · Esc キャンセル",
        "  d를 한 번 더 눌러 삭제 · Esc 취소",
        "  d erneut drücken zum Löschen · Esc abbrechen",
        "  appuyez encore sur d pour supprimer · Échap annuler",
        "  pulsa d de nuevo para eliminar · Esc cancelar",
        "  pressione d novamente para excluir · Esc cancelar",
        "  нажмите d ещё раз, чтобы удалить · Esc отмена"
    ),
    entry!(
        "auto.hint",
        "  j/k move · p/Enter pause/resume/claim/complete/toggle · d delete · r refresh · Esc close",
        "  j/k 移动 · p/Enter 暂停/恢复/认领/完成/切换 · d 删除 · r 刷新 · Esc 关闭",
        "  j/k 移動 · p/Enter 一時停止/再開/取得/完了/切替 · d 削除 · r 更新 · Esc 閉じる",
        "  j/k 이동 · p/Enter 일시정지/재개/가져오기/완료/전환 · d 삭제 · r 새로고침 · Esc 닫기",
        "  j/k bewegen · p/Enter pausieren/fortsetzen/übernehmen/abschließen/umschalten · d löschen · r aktualisieren · Esc schließen",
        "  j/k déplacer · p/Entrée pause/reprise/réclamer/terminer/basculer · d supprimer · r actualiser · Échap fermer",
        "  j/k mover · p/Enter pausar/reanudar/reclamar/completar/alternar · d eliminar · r actualizar · Esc cerrar",
        "  j/k mover · p/Enter pausar/retomar/reivindicar/concluir/alternar · d excluir · r atualizar · Esc fechar",
        "  j/k движение · p/Enter пауза/продолжить/взять/завершить/переключить · d удалить · r обновить · Esc закрыть"
    ),
    // ---- v4.0.0 QA: shared automation copy (GUI auto.t1/t4–t8, TUI panel, CLI) ----
    entry!(
        "automation.title",
        "Automation",
        "自动化编排",
        "自動化",
        "자동화",
        "Automatisierung",
        "Automatisation",
        "Automatización",
        "Automação",
        "Автоматизация"
    ),
    entry!(
        "automation.subtitle",
        "schedules, goals, team tasks, workflows, webhooks",
        "定时任务、目标、团队任务、工作流、Webhook",
        "スケジュール、目標、チームタスク、ワークフロー、Webhook",
        "일정, 목표, 팀 작업, 워크플로, 웹훅",
        "Zeitpläne, Ziele, Teamaufgaben, Workflows, Webhooks",
        "planifications, objectifs, tâches d'équipe, workflows, webhooks",
        "programaciones, objetivos, tareas de equipo, flujos de trabajo, webhooks",
        "agendamentos, objetivos, tarefas da equipe, fluxos de trabalho, webhooks",
        "расписания, цели, командные задачи, рабочие процессы, вебхуки"
    ),
    entry!(
        "automation.schedules",
        "Schedules",
        "定时任务",
        "スケジュール",
        "일정",
        "Zeitpläne",
        "Planifications",
        "Programaciones",
        "Agendamentos",
        "Расписания"
    ),
    entry!(
        "automation.goals",
        "Goal",
        "目标",
        "目標",
        "목표",
        "Ziel",
        "Objectif",
        "Objetivo",
        "Objetivo",
        "Цель"
    ),
    entry!(
        "automation.team",
        "Team",
        "团队任务",
        "チーム",
        "팀",
        "Team",
        "Équipe",
        "Equipo",
        "Equipe",
        "Команда"
    ),
    entry!(
        "automation.workflows",
        "Workflows",
        "工作流",
        "ワークフロー",
        "워크플로",
        "Workflows",
        "Workflows",
        "Flujos de trabajo",
        "Fluxos de trabalho",
        "Рабочие процессы"
    ),
    entry!(
        "automation.webhooks",
        "Webhooks",
        "Webhook",
        "Webhook ルール",
        "웹훅",
        "Webhooks",
        "Webhooks",
        "Webhooks",
        "Webhooks",
        "Вебхуки"
    ),
    entry!(
        "automation.unread",
        "unread",
        "未读",
        "未読",
        "읽지 않음",
        "ungelesen",
        "non lus",
        "sin leer",
        "não lidos",
        "непрочитано"
    ),
    entry!(
        "automation.hint",
        "Run `close automation <section>` to list; `close <command> --help` for details.",
        "运行 `close automation <分组>` 查看列表；`close <命令> --help` 查看详细用法。",
        "`close automation <セクション>` で一覧を表示；詳細は `close <コマンド> --help`。",
        "`close automation <섹션>`으로 목록 보기; 자세한 내용은 `close <명령> --help`.",
        "`close automation <Bereich>` listet auf; Details mit `close <Befehl> --help`.",
        "`close automation <section>` pour lister ; `close <commande> --help` pour les détails.",
        "`close automation <sección>` para listar; `close <comando> --help` para los detalles.",
        "`close automation <seção>` para listar; `close <comando> --help` para detalhes.",
        "`close automation <раздел>` выводит список; подробности — `close <команда> --help`."
    ),
    entry!(
        "automation.empty",
        "no schedules, goals, team tasks, workflows or webhook rules yet",
        "还没有定时任务、目标、团队任务、工作流或 Webhook 规则",
        "スケジュール、目標、チームタスク、ワークフロー、Webhook ルールはまだありません",
        "아직 일정, 목표, 팀 작업, 워크플로, 웹훅 규칙이 없습니다",
        "noch keine Zeitpläne, Ziele, Teamaufgaben, Workflows oder Webhook-Regeln",
        "aucune planification, objectif, tâche d'équipe, workflow ou règle webhook pour l'instant",
        "aún no hay programaciones, objetivos, tareas de equipo, flujos de trabajo ni reglas webhook",
        "ainda não há agendamentos, metas, tarefas da equipe, fluxos de trabalho ou regras de webhook",
        "расписаний, целей, командных задач, рабочих процессов или правил вебхуков пока нет"
    ),
    entry!(
        "automation.keys",
        "  j/k move · p/Enter pause/resume/claim/complete/toggle · d delete · r refresh · Esc close",
        "  j/k 移动 · p/Enter 暂停/恢复/认领/完成/切换 · d 删除 · r 刷新 · Esc 关闭",
        "  j/k 移動 · p/Enter 一時停止/再開/取得/完了/切替 · d 削除 · r 更新 · Esc 閉じる",
        "  j/k 이동 · p/Enter 일시정지/재개/클레임/완료/전환 · d 삭제 · r 새로고침 · Esc 닫기",
        "  j/k bewegen · p/Enter pausieren/fortsetzen/übernehmen/abschließen/umschalten · d löschen · r aktualisieren · Esc schließen",
        "  j/k déplacer · p/Entrée pause/reprise/réclamer/terminer/basculer · d supprimer · r rafraîchir · Échap fermer",
        "  j/k mover · p/Enter pausar/reanudar/reclamar/completar/alternar · d eliminar · r actualizar · Esc cerrar",
        "  j/k mover · p/Enter pausar/retomar/reivindicar/concluir/alternar · d excluir · r atualizar · Esc fechar",
        "  j/k перемещение · p/Enter пауза/продолжить/взять/завершить/переключить · d удалить · r обновить · Esc закрыть"
    ),
    entry!(
        "automation.keys.confirm",
        "  Press d again to delete · Esc cancel",
        "  再按一次 d 删除 · Esc 取消",
        "  もう一度 d で削除 · Esc キャンセル",
        "  d를 한 번 더 눌러 삭제 · Esc 취소",
        "  d erneut drücken zum Löschen · Esc abbrechen",
        "  appuyez encore sur d pour supprimer · Échap annuler",
        "  pulsa d de nuevo para eliminar · Esc cancelar",
        "  pressione d novamente para excluir · Esc cancelar",
        "  нажмите d ещё раз для удаления · Esc отмена"
    ),
];

/// Raw translation for `lang` + `key`, falling back to the en column when the
/// selected cell is empty. Returns `None` only for an unknown key.
pub fn lookup(lang: Lang, key: &str) -> Option<&'static str> {
    let entry = TABLE.iter().find(|e| e.key == key)?;
    let s = entry.v[lang.index()];
    Some(if s.is_empty() { entry.v[0] } else { s })
}

/// Translate `key`; an unknown key returns the key itself so a missing entry is
/// visible in tests instead of rendering a blank line.
pub fn t(lang: Lang, key: &'static str) -> &'static str {
    lookup(lang, key).unwrap_or(key)
}

/// Fill `{name}` placeholders. Unknown placeholders stay visible (like
/// close-core's tool_text::fill) so a missing variable can never vanish.
pub fn fill(template: &str, vars: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len() + 16);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let name = &after[..close];
        match vars.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => {
                out.push('{');
                out.push_str(name);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Translate and fill placeholders.
pub fn tf(lang: Lang, key: &str, vars: &[(&str, &str)]) -> String {
    match lookup(lang, key) {
        Some(tmpl) => fill(tmpl, vars),
        None => key.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn placeholders(s: &str) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        let mut rest = s;
        while let Some(open) = rest.find('{') {
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else { break };
            let name = &after[..close];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c == '_') {
                out.insert(name.to_string());
            }
            rest = &after[close + 1..];
        }
        out
    }

    fn has_cjk(s: &str) -> bool {
        s.chars().any(|c| {
            let u = c as u32;
            (0x3400..=0x4DBF).contains(&u)
                || (0x4E00..=0x9FFF).contains(&u)
                || (0xF900..=0xFAFF).contains(&u)
                || (0x3040..=0x30FF).contains(&u)
                || (0xAC00..=0xD7AF).contains(&u)
        })
    }

    #[test]
    fn nine_locales_are_registered_in_manifest_order() {
        let codes: Vec<&str> = Lang::ALL.iter().map(|l| l.code()).collect();
        assert_eq!(codes, ["en", "zh", "ja", "ko", "de", "fr", "es", "pt", "ru"]);
        assert!(Lang::ALL.len() >= 8);
        for l in Lang::ALL {
            assert_eq!(Lang::from_code(l.code()), Some(l));
            assert_eq!(l.index(), Lang::ALL.iter().position(|x| *x == l).unwrap());
        }
        assert_eq!(Lang::parse_locale("zh_CN.UTF-8"), Lang::Zh);
        assert_eq!(Lang::parse_locale("ja-JP"), Lang::Ja);
        assert_eq!(Lang::parse_locale("pt_BR"), Lang::Pt);
        assert_eq!(Lang::parse_locale("de_AT@euro"), Lang::De);
        assert_eq!(Lang::parse_locale("C"), Lang::En);
        assert_eq!(Lang::parse_locale("C.UTF-8"), Lang::En);
        assert_eq!(Lang::parse_locale("POSIX"), Lang::En);
        assert_eq!(Lang::parse_locale("vi_VN"), Lang::En);
    }

    #[test]
    fn keys_are_unique_and_every_locale_fills_every_key() {
        let mut keys = BTreeSet::new();
        for e in TABLE {
            assert!(keys.insert(e.key), "duplicate i18n key {}", e.key);
            for l in Lang::ALL {
                let v = e.v[l.index()];
                assert!(!v.trim().is_empty(), "{}[{}] is empty", e.key, l.code());
            }
        }
        assert!(TABLE.len() >= 45, "terminal catalogue shrank: {}", TABLE.len());
    }

    #[test]
    fn placeholders_match_english_in_every_locale() {
        for e in TABLE {
            let want = placeholders(e.v[0]);
            for l in Lang::ALL {
                let got = placeholders(e.v[l.index()]);
                assert_eq!(got, want, "placeholder drift in {} [{}]", e.key, l.code());
            }
        }
    }

    #[test]
    fn cjk_guard_separates_cjk_and_latin_locales() {
        for e in TABLE {
            for l in Lang::ALL {
                let v = e.v[l.index()];
                if l.is_cjk() {
                    // ja/ko must carry their script in every translated value
                    // (except the punctuation-only join separator). zh keeps
                    // the pre-v3.2 literals, some of which were English chrome
                    // on purpose (asserted in the next test).
                    if e.key != "sum.join" && matches!(l, Lang::Ja | Lang::Ko) {
                        assert!(has_cjk(v), "{} [{}] has no CJK text: {v:?}", e.key, l.code());
                    }
                } else {
                    assert!(!has_cjk(v), "non-CJK locale {} leaked CJK in {}: {v:?}", l.code(), e.key);
                }
            }
        }
    }

    #[test]
    fn zh_column_preserves_the_pre_v32_literals() {
        let zh = |k| lookup(Lang::Zh, k).unwrap();
        assert_eq!(zh("tui.plan"), "计划");
        assert_eq!(zh("tui.plan.expand"), " · Enter 展开");
        assert_eq!(zh("tui.plan.collapse"), " · Enter 收起");
        assert_eq!(tf(Lang::Zh, "tui.plan.more", &[("n", "8")]), "… 还有 8 项");
        assert_eq!(tf(Lang::Zh, "tui.diff.more", &[("n", "3")]), "… 还有 3 行");
        assert_eq!(tf(Lang::Zh, "sum.read", &[("n", "2")]), "查看 2 个文件");
        assert_eq!(zh("tui.approval.denied_now"), "已拒绝 · 已通知模型");
        assert_eq!(zh("tui.approval.title"), "等待你的确认");
        assert_eq!(zh("tui.picker.title"), "会话列表");
        assert_eq!(zh("tui.ask.hint.free"), "  Enter 提交回答 · Ctrl+C 中断");
        assert_eq!(zh("tui.ready.hint"), "按 i 开始输入");
        assert_eq!(zh("auto.title"), "自动化");
        assert_eq!(zh("tui.ask.unanswered"), "（1 个未回答）");
        let untranslated = TABLE
            .iter()
            .filter(|e| e.key != "sum.join" && e.v[Lang::Zh.index()] == e.v[0])
            .map(|e| e.key)
            .collect::<Vec<_>>();
        assert!(untranslated.is_empty(), "zh cells still equal English: {untranslated:?}");
        let zh_cjk = TABLE.iter().filter(|e| has_cjk(e.v[Lang::Zh.index()])).count();
        assert!(zh_cjk >= 25, "zh column lost its Chinese strings: only {zh_cjk}");
        assert_eq!(zh("tui.approval.approved_running"), "已允许 · 正在执行…");
        assert_eq!(zh("cli.noSubcommand"), "close: 未指定子命令");
    }

    #[test]
    fn detection_precedence_is_close_lang_then_locale_vars_then_english() {
        let get = |name: &str| -> Option<String> {
            match name {
                "CLOSE_LANG" => Some("ja".into()),
                "LC_ALL" => Some("de_DE.UTF-8".into()),
                "LANG" => Some("fr_FR.UTF-8".into()),
                _ => None,
            }
        };
        assert_eq!(detect_with(get), Lang::Ja);
        let get2 = |name: &str| -> Option<String> {
            match name {
                "LC_ALL" => Some("de_DE.UTF-8".into()),
                "LANG" => Some("fr_FR.UTF-8".into()),
                _ => None,
            }
        };
        assert_eq!(detect_with(get2), Lang::De);
        let get3 = |name: &str| -> Option<String> {
            match name {
                "LANG" => Some("pt_BR.UTF-8".into()),
                _ => None,
            }
        };
        assert_eq!(detect_with(get3), Lang::Pt);
        let none = |_name: &str| -> Option<String> { None };
        assert_eq!(detect_with(none), Lang::En);
        let empty = |_name: &str| -> Option<String> { Some(String::new()) };
        assert_eq!(detect_with(empty), Lang::En);
    }

    #[test]
    fn fill_expands_known_placeholders_and_keeps_unknown_ones() {
        assert_eq!(fill("a {x} b {y}", &[("x", "1")]), "a 1 b {y}");
        assert_eq!(fill("bad {open", &[("open", "1")]), "bad {open");
        assert_eq!(tf(Lang::En, "sum.read", &[("n", "5")]), "viewed 5 files");
        assert_eq!(tf(Lang::Ja, "sum.read", &[("n", "5")]), "5 件のファイルを表示");
        assert_eq!(tf(Lang::En, "missing.key", &[]), "missing.key");
    }
}
