//! 中文原文 → 各语言译文的对照表。
//!
//! 新增界面文案时只需在这里补一行；未收录的键在运行时回退中文。

use std::collections::HashMap;
use std::sync::OnceLock;

use super::Lang;

pub struct Entry {
    pub zh: &'static str,
    pub en: &'static str,
    pub ja: &'static str,
    pub ko: &'static str,
    pub fr: &'static str,
    pub ru: &'static str,
}

macro_rules! e {
    ($zh:expr, $en:expr, $ja:expr, $ko:expr, $fr:expr, $ru:expr) => {
        Entry {
            zh: $zh,
            en: $en,
            ja: $ja,
            ko: $ko,
            fr: $fr,
            ru: $ru,
        }
    };
}

/// 静态索引仅在首次查询时构建。
fn index() -> &'static HashMap<&'static str, &'static Entry> {
    static INDEX: OnceLock<HashMap<&'static str, &'static Entry>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::with_capacity(ENTRIES.len());
        for entry in ENTRIES {
            map.insert(entry.zh, entry);
        }
        map
    })
}

pub fn lookup(lang: Lang, zh: &str) -> Option<&'static str> {
    let entry = index().get(zh)?;
    Some(match lang {
        Lang::Zh => entry.zh,
        Lang::En => entry.en,
        Lang::Ja => entry.ja,
        Lang::Ko => entry.ko,
        Lang::Fr => entry.fr,
        Lang::Ru => entry.ru,
    })
}

pub static ENTRIES: &[Entry] = &[
    // ── 设置页：分类大纲 ────────────────────────────────────────────────
    e!(
        "外观",
        "Appearance",
        "外観",
        "모양",
        "Apparence",
        "Внешний вид"
    ),
    e!(
        "桌面整理",
        "Desktop",
        "デスクトップ整理",
        "데스크톱 정리",
        "Bureau",
        "Рабочий стол"
    ),
    e!(
        "桌面时钟",
        "Clock",
        "デスクトップ時計",
        "데스크톱 시계",
        "Horloge",
        "Часы"
    ),
    e!(
        "桌面倒计时",
        "Countdown",
        "デスクトップタイマー",
        "데스크톱 카운트다운",
        "Compte à rebours",
        "Таймер"
    ),
    e!(
        "桌面宠物",
        "Pet",
        "デスクトップペット",
        "데스크톱 펫",
        "Mascotte",
        "Питомец"
    ),
    e!(
        "自动归类",
        "Auto-sort",
        "自動分類",
        "자동 분류",
        "Classement auto",
        "Автосортировка"
    ),
    e!(
        "剪贴板",
        "Clipboard",
        "クリップボード",
        "클립보드",
        "Presse-papiers",
        "Буфер обмена"
    ),
    e!(
        "待办提醒",
        "Reminders",
        "ToDo リマインダー",
        "할 일 알림",
        "Rappels",
        "Напоминания"
    ),
    e!("通用", "General", "一般", "일반", "Général", "Общие"),
    e!(
        "快捷键",
        "Hotkeys",
        "ショートカット",
        "단축키",
        "Raccourcis",
        "Горячие клавиши"
    ),
    // ── 设置页：分类摘要 ────────────────────────────────────────────────
    e!(
        "主题、动画与盒子底色",
        "Theme, motion and box colors",
        "テーマ・アニメーション・ボックスの色",
        "테마, 애니메이션 및 박스 색상",
        "Thème, animations et couleurs des boîtes",
        "Тема, анимация и цвет блоков"
    ),
    e!(
        "图标尺寸、网格、盒子默认值与磁吸",
        "Icon size, grid, box defaults and snapping",
        "アイコンサイズ・グリッド・既定値・スナップ",
        "아이콘 크기, 그리드, 박스 기본값 및 자석 정렬",
        "Taille des icônes, grille, valeurs par défaut et aimantation",
        "Размер значков, сетка, параметры блоков и привязка"
    ),
    e!(
        "数字/指针样式、颜色、透明度与位置",
        "Digital/analog styles, color, opacity and position",
        "デジタル・アナログのスタイル、色、透明度、位置",
        "디지털/아날로그 스타일, 색상, 투명도 및 위치",
        "Styles numérique/analogique, couleur, opacité et position",
        "Стили, цвет, прозрачность и положение"
    ),
    e!(
        "多个倒计时：快速新建、暂停与外观",
        "Multiple timers: quick add, pause and appearance",
        "複数タイマー：追加・一時停止・外観",
        "여러 타이머: 빠른 추가, 일시정지 및 모양",
        "Plusieurs minuteurs : ajout rapide, pause et apparence",
        "Несколько таймеров: добавление, пауза и вид"
    ),
    e!(
        "宠物图片、动效、点击提示与到期承接",
        "Pet image, animation, click tips and due alerts",
        "ペット画像・アニメ・クリック反応・期限通知",
        "펫 이미지, 애니메이션, 클릭 팁 및 기한 알림",
        "Image, animation, clics et alertes de la mascotte",
        "Изображение, анимация, подсказки и напоминания"
    ),
    e!(
        "新图标归类规则与已关闭盒子",
        "New icon sorting rules and closed boxes",
        "新しいアイコンの分類ルールと閉じたボックス",
        "새 아이콘 분류 규칙 및 닫힌 박스",
        "Règles de classement et boîtes fermées",
        "Правила сортировки и закрытые блоки"
    ),
    e!(
        "记录范围、容量与唤出热键",
        "Capture scope, capacity and hotkey",
        "記録範囲・容量・呼び出しキー",
        "기록 범위, 용량 및 호출 단축키",
        "Portée, capacité et raccourci",
        "Область записи, объём и горячая клавиша"
    ),
    e!(
        "到期提醒与每日时刻",
        "Due reminders and daily time",
        "期限リマインダーと毎日の時刻",
        "기한 알림 및 매일 시각",
        "Rappels et heure quotidienne",
        "Напоминания и ежедневное время"
    ),
    e!(
        "开机自启、启动延迟与数据位置",
        "Autostart, launch delay and data location",
        "自動起動・起動遅延・データの場所",
        "자동 시작, 시작 지연 및 데이터 위치",
        "Démarrage auto, délai et emplacement des données",
        "Автозапуск, задержка и расположение данных"
    ),
    e!(
        "常用操作速查",
        "Quick reference",
        "よく使う操作一覧",
        "자주 쓰는 작업 안내",
        "Aide-mémoire",
        "Краткий справочник"
    ),
    // ── 设置页：外观 ────────────────────────────────────────────────────
    e!("主题", "Theme", "テーマ", "테마", "Thème", "Тема"),
    e!(
        "主题模式",
        "Theme mode",
        "テーマモード",
        "테마 모드",
        "Mode de thème",
        "Режим темы"
    ),
    e!(
        "启用平滑动画",
        "Enable smooth animations",
        "スムーズなアニメーション",
        "부드러운 애니메이션 사용",
        "Activer les animations fluides",
        "Плавная анимация"
    ),
    e!(
        "浅色/深色/跟随系统；动画克制，不影响滚动与拖拽性能。",
        "Light/dark/system; animations are subtle and won't affect scrolling or dragging.",
        "ライト/ダーク/システムに従う。アニメーションは控えめで、スクロールやドラッグの性能に影響しません。",
        "라이트/다크/시스템 설정. 애니메이션은 절제되어 스크롤과 드래그 성능에 영향을 주지 않습니다.",
        "Clair/sombre/système ; animations discrètes, sans impact sur le défilement ni le glisser.",
        "Светлая/тёмная/системная; анимация сдержанная и не влияет на прокрутку и перетаскивание."
    ),
    e!(
        "盒子外观",
        "Box appearance",
        "ボックスの外観",
        "박스 모양",
        "Apparence des boîtes",
        "Внешний вид блоков"
    ),
    e!(
        "背景不透明度",
        "Background opacity",
        "背景の不透明度",
        "배경 불투명도",
        "Opacité du fond",
        "Непрозрачность фона"
    ),
    e!(
        "仅影响盒子背景填充，图标、文字与边框不受影响。",
        "Only affects the box background; icons, text and borders are unchanged.",
        "ボックスの背景のみに影響し、アイコン・文字・枠線は変わりません。",
        "박스 배경에만 적용되며 아이콘, 텍스트, 테두리는 그대로입니다.",
        "N'affecte que le fond des boîtes ; icônes, textes et bordures restent inchangés.",
        "Влияет только на фон блоков; значки, текст и рамки не меняются."
    ),
    e!(
        "默认配色",
        "Default color",
        "既定の色",
        "기본 색상",
        "Couleur par défaut",
        "Цвет по умолчанию"
    ),
    e!(
        "显示文件名",
        "Show file names",
        "ファイル名を表示",
        "파일 이름 표시",
        "Afficher les noms de fichiers",
        "Показывать имена файлов"
    ),
    // ── 设置页：桌面整理 ────────────────────────────────────────────────
    e!(
        "图标与网格",
        "Icons & grid",
        "アイコンとグリッド",
        "아이콘 및 그리드",
        "Icônes et grille",
        "Значки и сетка"
    ),
    e!(
        "图标大小",
        "Icon size",
        "アイコンサイズ",
        "아이콘 크기",
        "Taille des icônes",
        "Размер значков"
    ),
    e!(
        "网格间距",
        "Grid spacing",
        "グリッド間隔",
        "그리드 간격",
        "Espacement de la grille",
        "Интервал сетки"
    ),
    e!(
        "图标与文字间距",
        "Icon-label gap",
        "アイコンと文字の間隔",
        "아이콘-텍스트 간격",
        "Écart icône-texte",
        "Отступ значок-подпись"
    ),
    e!(
        "逻辑点，随屏幕缩放。",
        "Logical points, scaled with the display.",
        "論理ポイント。画面の拡大率に追従します。",
        "논리 포인트이며 화면 배율에 따라 조정됩니다.",
        "Points logiques, adaptés à l'échelle de l'écran.",
        "Логические точки, масштабируются вместе с экраном."
    ),
    e!(
        "新建盒子默认值",
        "New box defaults",
        "新規ボックスの既定値",
        "새 박스 기본값",
        "Valeurs par défaut des nouvelles boîtes",
        "Параметры новых блоков"
    ),
    e!(
        "默认尺寸",
        "Default size",
        "既定のサイズ",
        "기본 크기",
        "Taille par défaut",
        "Размер по умолчанию"
    ),
    e!(
        "默认宽度",
        "Default width",
        "既定の幅",
        "기본 너비",
        "Largeur par défaut",
        "Ширина по умолчанию"
    ),
    e!(
        "默认高度",
        "Default height",
        "既定の高さ",
        "기본 높이",
        "Hauteur par défaut",
        "Высота по умолчанию"
    ),
    e!(
        "磁吸距离",
        "Snap distance",
        "スナップ距離",
        "자석 거리",
        "Distance d'aimantation",
        "Дистанция прилипания"
    ),
    e!("宽 {}", "W {}", "幅 {}", "너비 {}", "L {}", "Ш {}"),
    e!("高 {}", "H {}", "高さ {}", "높이 {}", "H {}", "В {}"),
    e!(
        "默认视图",
        "Default view",
        "既定の表示",
        "기본 보기",
        "Vue par défaut",
        "Вид по умолчанию"
    ),
    e!(
        "桌面行为",
        "Desktop behavior",
        "デスクトップの動作",
        "데스크톱 동작",
        "Comportement du bureau",
        "Поведение рабочего стола"
    ),
    e!(
        "桌面图标排序",
        "Desktop icon order",
        "デスクトップアイコンの並び順",
        "데스크톱 아이콘 정렬",
        "Ordre des icônes",
        "Порядок значков"
    ),
    e!(
        "拖到已占格",
        "Drop on occupied cell",
        "使用中のセルにドロップ",
        "사용 중인 칸에 놓기",
        "Dépôt sur une case occupée",
        "Перетаскивание на занятую ячейку"
    ),
    e!(
        "交换：两项互换格子；生成新盒子：在落点新建盒子并收纳两项。",
        "Swap: the two items exchange cells; New box: create a box at the drop point and store both.",
        "入れ替え：2 項目のセルを交換。新規ボックス：ドロップ位置にボックスを作り 2 項目を収納。",
        "교체: 두 항목의 칸을 맞바꿉니다. 새 박스: 놓은 위치에 박스를 만들어 두 항목을 담습니다.",
        "Échanger : les deux éléments permutent ; Nouvelle boîte : crée une boîte au point de dépôt.",
        "Обмен: элементы меняются ячейками; Новый блок: создать блок в точке сброса."
    ),
    e!(
        "接管桌面",
        "Take over desktop",
        "デスクトップを引き継ぐ",
        "데스크톱 인계",
        "Prendre le contrôle du bureau",
        "Перехват рабочего стола"
    ),
    e!(
        "隐藏系统图标",
        "Hide system icons",
        "システムアイコンを隠す",
        "시스템 아이콘 숨기기",
        "Masquer les icônes système",
        "Скрыть системные значки"
    ),
    e!(
        "接管后系统图标层会被隐藏，退出时自动恢复；第三方桌面环境可能无法接管。",
        "The system icon layer is hidden while running and restored on exit; third-party desktop shells may not be supported.",
        "実行中はシステムのアイコン層を隠し、終了時に自動で戻します。サードパーティ製のデスクトップ環境では引き継げない場合があります。",
        "실행 중에는 시스템 아이콘 레이어를 숨기고 종료 시 자동으로 복원합니다. 타사 데스크톱 환경은 인계되지 않을 수 있습니다.",
        "La couche d'icônes système est masquée puis restaurée à la fermeture ; certains bureaux tiers ne sont pas pris en charge.",
        "Слой системных значков скрывается и восстанавливается при выходе; сторонние оболочки могут не поддерживаться."
    ),
    e!(
        "盒子磁吸",
        "Box snapping",
        "ボックスのスナップ",
        "박스 자석 정렬",
        "Aimantation des boîtes",
        "Привязка блоков"
    ),
    e!("启用", "Enable", "有効", "사용", "Activer", "Включить"),
    e!(
        "靠近其它盒子或工作区边缘时自动对齐，0 表示关闭吸附。",
        "Snap to other boxes or work-area edges; 0 disables snapping.",
        "他のボックスや作業領域の端に近づくと整列します。0 でスナップ無効。",
        "다른 박스나 작업 영역 가장자리에 가까워지면 정렬됩니다. 0은 자석 정렬 끔.",
        "Aligne sur les autres boîtes ou les bords de la zone de travail ; 0 désactive l'aimantation.",
        "Выравнивание по другим блокам и краям рабочей области; 0 отключает привязку."
    ),
    // ── 设置页：桌面时钟 ────────────────────────────────────────────────
    e!(
        "位置与尺寸",
        "Position & size",
        "位置とサイズ",
        "위치 및 크기",
        "Position et taille",
        "Положение и размер"
    ),
    e!("大小", "Size", "サイズ", "크기", "Taille", "Размер"),
    e!(
        "快速定位",
        "Quick position",
        "クイック配置",
        "빠른 위치",
        "Position rapide",
        "Быстрое положение"
    ),
    e!(
        "也可以直接在桌面上拖动时钟微调位置，松开即保存；九宫格以时钟当前所在屏幕的工作区为基准，点击立即生效，结果始终落在工作区内，不会被任务栏压住。",
        "You can also drag the clock on the desktop; the position is saved on release. The 3×3 grid uses the current screen's work area, applies instantly and always keeps the clock clear of the taskbar.",
        "デスクトップ上で時計をドラッグしても微調整でき、離すと保存されます。3×3 グリッドは現在の画面の作業領域が基準で、押すとすぐ反映され、タスクバーに隠れません。",
        "데스크톱에서 시계를 직접 끌어 미세 조정할 수 있으며 놓으면 저장됩니다. 3×3 격자는 현재 화면의 작업 영역 기준으로 즉시 적용되고 작업 표시줄에 가리지 않습니다.",
        "Vous pouvez aussi faire glisser l'horloge ; la position est enregistrée au relâchement. La grille 3×3 se base sur la zone de travail de l'écran actuel et évite la barre des tâches.",
        "Часы можно перетаскивать; положение сохраняется после отпускания. Сетка 3×3 использует рабочую область текущего экрана и не перекрывает панель задач."
    ),
    e!(
        "显示桌面时钟",
        "Show desktop clock",
        "デスクトップ時計を表示",
        "데스크톱 시계 표시",
        "Afficher l'horloge",
        "Показывать часы"
    ),
    e!("样式", "Style", "スタイル", "스타일", "Style", "Стиль"),
    e!(
        "切换样式后本卡片内的选项随之切换，位置与尺寸保持共用。",
        "Switching style changes the options in this card; position and size stay shared.",
        "スタイルを切り替えるとこのカード内の項目が変わります。位置とサイズは共通です。",
        "스타일을 바꾸면 이 카드의 옵션이 바뀌며 위치와 크기는 공유됩니다.",
        "Changer de style adapte les options de cette carte ; position et taille restent communes.",
        "При смене стиля меняются параметры в этой карточке; положение и размер общие."
    ),
    e!(
        "数字皮肤",
        "Digital skin",
        "デジタルスキン",
        "디지털 스킨",
        "Habillage numérique",
        "Стиль цифр"
    ),
    e!(
        "显示秒",
        "Show seconds",
        "秒を表示",
        "초 표시",
        "Afficher les secondes",
        "Показывать секунды"
    ),
    e!(
        "显示日期",
        "Show date",
        "日付を表示",
        "날짜 표시",
        "Afficher la date",
        "Показывать дату"
    ),
    e!(
        "字号只由高度决定；显示秒时保持时/分字号不变，组件整体向右加宽。贴右边缘时向左扩展，不会裁掉秒位；开关秒位是即时重排，不做补间。",
        "Font size depends only on height; seconds keep the hour/minute size and widen the widget to the right, or to the left near the right edge. Toggling seconds reflows instantly without tweening.",
        "文字サイズは高さだけで決まります。秒を表示しても時・分のサイズは変えず、右へ広げます（右端付近では左へ）。秒の表示切り替えは即時再配置で、補間しません。",
        "글자 크기는 높이로만 정해집니다. 초를 표시해도 시/분 크기는 유지하고 오른쪽으로 넓히며, 오른쪽 가장자리에서는 왼쪽으로 확장합니다. 초 표시 전환은 즉시 재배치됩니다.",
        "La taille dépend uniquement de la hauteur ; les secondes conservent la taille heures/minutes et élargissent le widget vers la droite (vers la gauche près du bord droit). Le basculement est instantané.",
        "Размер шрифта зависит только от высоты; секунды не меняют размер часов/минут и расширяют виджет вправо (у правого края — влево). Переключение мгновенное, без анимации."
    ),
    e!(
        "表盘材质",
        "Dial material",
        "文字盤の素材",
        "다이얼 재질",
        "Matière du cadran",
        "Материал циферблата"
    ),
    e!(
        "表盘刻度",
        "Dial ticks",
        "文字盤の目盛り",
        "다이얼 눈금",
        "Graduations",
        "Деления циферблата"
    ),
    e!(
        "表针材质",
        "Hand style",
        "針の素材",
        "바늘 스타일",
        "Style des aiguilles",
        "Стиль стрелок"
    ),
    e!(
        "「{}」与「{}」共用同一针型",
        "\"{}\" and \"{}\" share the same hand style",
        "「{}」と「{}」は同じ針型を共有します",
        "\"{}\"와 \"{}\"는 같은 바늘 스타일을 공유합니다",
        "« {} » et « {} » partagent le même style d'aiguilles",
        "«{}» и «{}» используют один стиль стрелок"
    ),
    e!(
        "{}（与{}共用）",
        "{} (shared with {})",
        "{}（{}と共通）",
        "{} ({}와 공유)",
        "{} (partagé avec {})",
        "{} (общий с {})"
    ),
    e!(
        "成套搭配",
        "Matching sets",
        "セットで合わせる",
        "세트 조합",
        "Ensembles assortis",
        "Готовые наборы"
    ),
    e!(
        "颜色与不透明度对所有材质生效；浅色盘面会自动把指针压暗、深色盘面自动提亮以保证可读（保留色相），秒针改用材质强调色。木纹/皮革/钢面/纸色/霓虹灯管等固有材质色不随所选颜色改变。",
        "Color and opacity apply to all materials. Light dials get darker hands and dark dials brighter ones for readability (hue preserved); the second hand uses the material accent. Inherent material colors (wood, leather, steel, paper, neon) do not follow the selected color.",
        "色と不透明度はすべての素材に適用されます。明るい文字盤では針を暗く、暗い文字盤では明るくして読みやすくし（色相は保持）、秒針は素材のアクセント色になります。木目・革・鋼・紙・ネオンの固有色は選択色に従いません。",
        "색상과 불투명도는 모든 재질에 적용됩니다. 밝은 다이얼은 바늘을 어둡게, 어두운 다이얼은 밝게 조정해 가독성을 유지하며(색상 유지), 초침은 재질 강조색을 씁니다. 나무/가죽/강철/종이/네온 고유색은 선택한 색을 따르지 않습니다.",
        "Couleur et opacité s'appliquent à toutes les matières. Les cadrans clairs assombrissent les aiguilles, les sombres les éclairent (teinte préservée) ; la trotteuse prend la couleur d'accent. Les couleurs propres (bois, cuir, acier, papier, néon) restent inchangées.",
        "Цвет и прозрачность применяются ко всем материалам. На светлых циферблатах стрелки темнеют, на тёмных светлеют (оттенок сохраняется), секундная стрелка берёт акцентный цвет. Собственные цвета материалов (дерево, кожа, сталь, бумага, неон) не меняются."
    ),
    e!(
        "表盘与表针可分别选择，也可用「成套搭配」一键同风格；「表盘刻度」对全部指针材质生效。表针按所属表盘命名、顺序与表盘一致；玻璃、纸质、霓虹、阴阳鱼复用对应针型。",
        "Dial and hands can be chosen separately, or matched in one click. Tick style applies to every hand material. Hands are named after their dials in the same order; glass, paper, neon and yin-yang reuse existing hands.",
        "文字盤と針は別々に選べ、「セットで合わせる」で一括統一もできます。「文字盤の目盛り」はすべての針素材に適用され、針は対応する文字盤名で同じ順に並びます。ガラス・紙・ネオン・陰陽は既存の針型を再利用します。",
        "다이얼과 바늘은 따로 선택하거나 '세트 조합'으로 한 번에 맞출 수 있습니다. 눈금 스타일은 모든 바늘 재질에 적용되며, 바늘은 다이얼 이름과 순서를 따릅니다. 유리/종이/네온/음양은 기존 바늘을 재사용합니다.",
        "Cadran et aiguilles se choisissent séparément ou s'accordent en un clic. Les graduations s'appliquent à toutes les matières ; les aiguilles suivent le nom et l'ordre des cadrans. Verre, papier, néon et yin-yang réutilisent des aiguilles existantes.",
        "Циферблат и стрелки выбираются отдельно или сочетаются одним нажатием. Деления применяются ко всем материалам; стрелки названы по циферблатам в том же порядке. Стекло, бумага, неон и инь-ян используют готовые стрелки."
    ),
    e!(
        "关闭「显示秒」时只在整分钟刷新，指针同样按分更新，空闲不持续重绘。",
        "With seconds off, it refreshes only on whole minutes; hands update by the minute and idle time does not repaint continuously.",
        "秒を非表示にすると毎分の更新のみになり、針も分単位で動きます。アイドル時に再描画し続けません。",
        "초 표시를 끄면 정각마다만 갱신되고 바늘도 분 단위로 움직이며, 유휴 시 계속 다시 그리지 않습니다.",
        "Sans secondes, rafraîchissement à chaque minute ; les aiguilles suivent et aucun repaint continu au repos.",
        "Без секунд обновление раз в минуту; стрелки движутся поминутно, в простое перерисовки нет."
    ),
    e!(
        "显示秒时保持时/分卡片尺寸不变，只把组件整体向右加宽；贴右边缘时向左扩展。日期行固定在卡片组下方。",
        "With seconds, hour/minute cards keep their size and the widget widens to the right, or left near the right edge. The date row stays below the cards.",
        "秒を表示しても時・分カードのサイズは変えず、右へ広げます（右端付近では左へ）。日付行はカード群の下に固定されます。",
        "초를 표시해도 시/분 카드 크기는 유지하고 오른쪽으로 넓히며, 오른쪽 가장자리에서는 왼쪽으로 확장합니다. 날짜 줄은 카드 아래에 고정됩니다.",
        "Avec secondes, les cartes heures/minutes gardent leur taille et le widget s'élargit à droite (à gauche près du bord). La date reste sous les cartes.",
        "С секундами карточки часов/минут не меняются, виджет расширяется вправо (у края — влево). Строка даты остаётся под карточками."
    ),
    e!(
        "翻页时长固定 320ms，只翻数值变化的那一位；空闲仍按时间边界重绘，仅翻页期间补帧。",
        "Flip animation is a fixed 320 ms and only flips changed digits; idle redraws follow time boundaries and extra frames only run while flipping.",
        "めくりは 320ms 固定で、変化した桁だけをめくります。アイドル時は時刻の境界で再描画し、めくり中のみ追加フレームを描きます。",
        "넘김 애니메이션은 320ms로 고정되며 값이 바뀐 자리만 넘깁니다. 유휴 시에는 시간 경계에서 다시 그리고 넘기는 동안만 추가 프레임을 그립니다.",
        "Le rabat dure 320 ms et n'anime que les chiffres modifiés ; au repos, redessin aux limites de temps, images supplémentaires seulement pendant le rabat.",
        "Переворот длится 320 мс и анимирует только изменённые цифры; в простое перерисовка по границам времени, лишние кадры только во время переворота."
    ),
    e!(
        "不透明度",
        "Opacity",
        "不透明度",
        "불투명도",
        "Opacité",
        "Непрозрачность"
    ),
    e!("颜色", "Color", "色", "색상", "Couleur", "Цвет"),
    // ── 设置页：倒计时 ──────────────────────────────────────────────────
    e!(
        "快速新建",
        "Quick add",
        "クイック追加",
        "빠른 추가",
        "Ajout rapide",
        "Быстрое добавление"
    ),
    e!(
        "{} 分钟",
        "{} min",
        "{} 分",
        "{}분",
        "{} min",
        "{} мин"
    ),
    e!("自定义", "Custom", "カスタム", "사용자 지정", "Personnalisé", "Своё"),
    e!(
        "标题（如：距离下班还有）",
        "Title (e.g. Time until off work)",
        "タイトル（例：退勤まで）",
        "제목 (예: 퇴근까지)",
        "Titre (ex. : avant la fin du travail)",
        "Заголовок (например, до конца работы)"
    ),
    e!("新建", "Create", "作成", "만들기", "Créer", "Создать"),
    e!(
        "标题可写成「距离下班还有」这类措辞，显示在卡片上方；留空则只显示卡片。最多同时 {} 个；到零后保持显示，点击组件可重新开始。",
        "The title appears above the card (e.g. Time until off work); leave it empty to show only the card. Up to {} at once; at zero it stays visible and clicking restarts it.",
        "タイトルは「退勤まで」などの文言をカード上部に表示します。空ならカードのみ。同時に最大 {} 個。0 になっても表示され、クリックで再開できます。",
        "제목은 카드 위에 표시됩니다(예: 퇴근까지). 비우면 카드만 표시됩니다. 최대 {}개 동시 사용; 0이 되면 계속 표시되며 클릭하면 다시 시작합니다.",
        "Le titre s'affiche au-dessus de la carte ; vide, seule la carte reste. Jusqu'à {} à la fois ; à zéro il reste visible et un clic le relance.",
        "Заголовок отображается над карточкой; пустой — только карточка. До {} одновременно; на нуле остаётся и перезапускается кликом."
    ),
    e!(
        "所有倒计时共用颜色、透明度与大小；每个实例的位置单独记忆，可拖动到任意屏幕。",
        "All timers share color, opacity and size; each remembers its own position and can be dragged to any screen.",
        "すべてのタイマーで色・透明度・サイズを共有し、位置は個別に記憶して任意の画面へドラッグできます。",
        "모든 타이머가 색상, 투명도, 크기를 공유하며 위치는 개별 기억되어 어느 화면으로든 끌 수 있습니다.",
        "Tous les minuteurs partagent couleur, opacité et taille ; chacun mémorise sa position et se déplace sur tout écran.",
        "Все таймеры используют общий цвет, прозрачность и размер; положение запоминается отдельно."
    ),
    e!(
        "现有倒计时",
        "Existing timers",
        "既存のタイマー",
        "기존 타이머",
        "Minuteurs existants",
        "Существующие таймеры"
    ),
    e!(
        "自定义标题",
        "Custom title",
        "カスタムタイトル",
        "사용자 지정 제목",
        "Titre personnalisé",
        "Свой заголовок"
    ),
    e!(
        "{} 天 {}",
        "{} d {}",
        "{} 日 {}",
        "{}일 {}",
        "{} j {}",
        "{} д {}"
    ),
    e!(
        "已结束",
        "Finished",
        "終了",
        "종료됨",
        "Terminé",
        "Завершено"
    ),
    e!("剩 {}", "{} left", "残り {}", "{} 남음", "Reste {}", "Осталось {}"),
    e!(
        "已暂停 · 剩 {}",
        "Paused · {} left",
        "一時停止中 · 残り {}",
        "일시정지됨 · {} 남음",
        "En pause · reste {}",
        "Пауза · осталось {}"
    ),
    e!("暂停", "Pause", "一時停止", "일시정지", "Pause", "Пауза"),
    e!("继续", "Resume", "再開", "계속", "Reprendre", "Продолжить"),
    e!("重开", "Restart", "リセット", "재시작", "Relancer", "Заново"),
    e!("删除", "Delete", "削除", "삭제", "Supprimer", "Удалить"),
    // ── 设置页：自动归类 ────────────────────────────────────────────────
    e!(
        "新桌面图标自动归类",
        "Auto-sort new desktop icons",
        "新しいデスクトップアイコンを自動分類",
        "새 데스크톱 아이콘 자동 분류",
        "Classer automatiquement les nouvelles icônes",
        "Автосортировка новых значков"
    ),
    e!(
        "立即整理现有图标",
        "Sort existing icons now",
        "既存のアイコンを今すぐ整理",
        "기존 아이콘 지금 정리",
        "Classer les icônes existantes",
        "Упорядочить значки сейчас"
    ),
    e!(
        "新建剪贴板盒",
        "New clipboard box",
        "クリップボードボックスを追加",
        "새 클립보드 박스",
        "Nouvelle boîte presse-papiers",
        "Новый блок буфера обмена"
    ),
    e!(
        "新建待办盒（可多开）",
        "New ToDo box (multiple allowed)",
        "ToDo ボックスを追加（複数可）",
        "새 할 일 박스 (여러 개 가능)",
        "Nouvelle boîte ToDo (plusieurs possibles)",
        "Новый блок задач (можно несколько)"
    ),
    e!(
        "首次启动会创建「文件盒子」「目录盒子」；文件盒子内按类型分组连续排列。",
        "On first launch, File and Folder boxes are created; the File box groups items by type.",
        "初回起動時に「ファイルボックス」「フォルダーボックス」を作成します。ファイルボックス内は種類ごとにまとまります。",
        "첫 실행 시 파일 박스와 폴더 박스가 생성되며, 파일 박스는 종류별로 묶입니다.",
        "Au premier lancement, des boîtes Fichiers et Dossiers sont créées ; la boîte Fichiers regroupe par type.",
        "При первом запуске создаются блоки «Файлы» и «Папки»; в блоке файлов элементы сгруппированы по типу."
    ),
    e!(
        "缺少分类盒子：请重新开启自动归类或手动新建后重启。",
        "Sorting boxes are missing: re-enable auto-sort or create one manually, then restart.",
        "分類ボックスがありません。自動分類を再度有効にするか手動で作成して再起動してください。",
        "분류 박스가 없습니다. 자동 분류를 다시 켜거나 직접 만든 뒤 재시작하세요.",
        "Boîtes de classement manquantes : réactivez le classement auto ou créez-en une, puis redémarrez.",
        "Блоки сортировки отсутствуют: включите автосортировку или создайте блок вручную и перезапустите."
    ),
    e!(
        "大类去向",
        "Category targets",
        "カテゴリの移動先",
        "분류 대상",
        "Destination des catégories",
        "Назначение категорий"
    ),
    e!(
        "已关闭的盒子",
        "Closed boxes",
        "閉じたボックス",
        "닫힌 박스",
        "Boîtes fermées",
        "Закрытые блоки"
    ),
    e!(
        "没有已关闭的盒子；盒子菜单中的「关闭」只隐藏并完整保留内容。",
        "No closed boxes. \"Close\" in the box menu only hides the box and keeps its contents.",
        "閉じたボックスはありません。ボックスメニューの「閉じる」は隠すだけで内容は保持します。",
        "닫힌 박스가 없습니다. 박스 메뉴의 '닫기'는 숨기기만 하고 내용은 유지합니다.",
        "Aucune boîte fermée. « Fermer » dans le menu masque la boîte sans perdre son contenu.",
        "Закрытых блоков нет. «Закрыть» в меню только скрывает блок, сохраняя содержимое."
    ),
    e!("文件盒", "File box", "ファイルボックス", "파일 박스", "Boîte fichiers", "Блок файлов"),
    e!("目录盒", "Folder box", "フォルダーボックス", "폴더 박스", "Boîte dossiers", "Блок папок"),
    e!(
        "剪贴板盒",
        "Clipboard box",
        "クリップボードボックス",
        "클립보드 박스",
        "Boîte presse-papiers",
        "Блок буфера обмена"
    ),
    e!("待办盒", "ToDo box", "ToDo ボックス", "할 일 박스", "Boîte ToDo", "Блок задач"),
    e!("普通盒", "Normal box", "通常ボックス", "일반 박스", "Boîte normale", "Обычный блок"),
    e!("{}（{}）", "{} ({})", "{}（{}）", "{} ({})", "{} ({})", "{} ({})"),
    e!("重新打开", "Reopen", "再度開く", "다시 열기", "Rouvrir", "Открыть снова"),
    // ── 设置页：剪贴板 ──────────────────────────────────────────────────
    e!(
        "记录范围",
        "Capture scope",
        "記録範囲",
        "기록 범위",
        "Portée",
        "Область записи"
    ),
    e!(
        "记录剪贴板内容",
        "Record clipboard content",
        "クリップボードの内容を記録",
        "클립보드 내용 기록",
        "Enregistrer le presse-papiers",
        "Записывать буфер обмена"
    ),
    e!(
        "选中后自动粘贴（Ctrl+V）",
        "Auto-paste on select (Ctrl+V)",
        "選択時に自動貼り付け（Ctrl+V）",
        "선택 시 자동 붙여넣기 (Ctrl+V)",
        "Collage auto à la sélection (Ctrl+V)",
        "Автовставка при выборе (Ctrl+V)"
    ),
    e!(
        "记录图片",
        "Record images",
        "画像を記録",
        "이미지 기록",
        "Enregistrer les images",
        "Записывать изображения"
    ),
    e!(
        "记录文件列表",
        "Record file lists",
        "ファイル一覧を記録",
        "파일 목록 기록",
        "Enregistrer les listes de fichiers",
        "Записывать списки файлов"
    ),
    e!(
        "忽略密码管理类应用",
        "Ignore password managers",
        "パスワード管理アプリを除外",
        "암호 관리 앱 무시",
        "Ignorer les gestionnaires de mots de passe",
        "Игнорировать менеджеры паролей"
    ),
    e!(
        "容量与过滤",
        "Capacity & filters",
        "容量とフィルター",
        "용량 및 필터",
        "Capacité et filtres",
        "Объём и фильтры"
    ),
    e!(
        "最大记录条数",
        "Max entries",
        "最大件数",
        "최대 항목 수",
        "Nombre max d'entrées",
        "Максимум записей"
    ),
    e!(
        "总容量上限",
        "Total size limit",
        "合計容量の上限",
        "총 용량 한도",
        "Limite de taille totale",
        "Общий лимит размера"
    ),
    e!(
        "忽略长文本",
        "Skip long text",
        "長いテキストを除外",
        "긴 텍스트 무시",
        "Ignorer les longs textes",
        "Пропускать длинный текст"
    ),
    e!("{} 字符", "{} chars", "{} 文字", "{}자", "{} car.", "{} симв."),
    e!(
        "忽略的进程名",
        "Ignored processes",
        "除外するプロセス名",
        "무시할 프로세스",
        "Processus ignorés",
        "Игнорируемые процессы"
    ),
    e!(
        "如 keepass.exe, 1password.exe",
        "e.g. keepass.exe, 1password.exe",
        "例：keepass.exe, 1password.exe",
        "예: keepass.exe, 1password.exe",
        "ex. : keepass.exe, 1password.exe",
        "напр. keepass.exe, 1password.exe"
    ),
    e!(
        "唤出与清理",
        "Hotkey & cleanup",
        "呼び出しとクリア",
        "호출 및 정리",
        "Raccourci et nettoyage",
        "Вызов и очистка"
    ),
    e!(
        "唤出热键",
        "Hotkey",
        "呼び出しキー",
        "호출 단축키",
        "Raccourci",
        "Горячая клавиша"
    ),
    e!(
        "热键需包含至少一个修饰键与一个字母/数字/F1-F24；非法或与启动台相同的组合不会被保存。",
        "A hotkey needs at least one modifier and a letter/digit/F1-F24; invalid combos or duplicates of the launcher hotkey are not saved.",
        "ホットキーには修飾キーと英字/数字/F1-F24 が最低 1 つずつ必要です。不正な組み合わせやランチャーと同じ組み合わせは保存されません。",
        "단축키에는 보조키와 문자/숫자/F1-F24가 각각 하나 이상 필요합니다. 잘못된 조합이나 런처와 같은 조합은 저장되지 않습니다.",
        "Un raccourci exige un modificateur et une lettre/chiffre/F1-F24 ; les combinaisons invalides ou identiques au lanceur ne sont pas enregistrées.",
        "Нужен хотя бы один модификатор и буква/цифра/F1-F24; недопустимые комбинации и совпадения с лаунчером не сохраняются."
    ),
    e!(
        "搜索、类型筛选、置顶、删除、双击粘贴、暂停、清空均可在剪贴板盒内操作。",
        "Search, type filters, pin, delete, double-click paste, pause and clear are all available in the clipboard box.",
        "検索・種類フィルター・ピン留め・削除・ダブルクリック貼り付け・一時停止・クリアはクリップボードボックス内で操作できます。",
        "검색, 종류 필터, 고정, 삭제, 더블클릭 붙여넣기, 일시정지, 비우기는 클립보드 박스에서 할 수 있습니다.",
        "Recherche, filtres, épinglage, suppression, double-clic pour coller, pause et effacement sont dans la boîte.",
        "Поиск, фильтры, закрепление, удаление, вставка двойным щелчком, пауза и очистка доступны в блоке буфера."
    ),
    e!(
        "清空历史",
        "Clear history",
        "履歴を消去",
        "기록 비우기",
        "Effacer l'historique",
        "Очистить историю"
    ),
    e!(
        "清空全部历史（含置顶项），不可恢复。",
        "Clears all history including pinned items; this cannot be undone.",
        "ピン留めを含む全履歴を消去します。元に戻せません。",
        "고정 항목을 포함한 모든 기록을 비웁니다. 되돌릴 수 없습니다.",
        "Efface tout l'historique, éléments épinglés compris. Irréversible.",
        "Удаляет всю историю, включая закреплённые. Необратимо."
    ),
    // ── 设置页：桌面宠物 ────────────────────────────────────────────────
    e!(
        "启用桌面宠物",
        "Enable desktop pet",
        "デスクトップペットを有効化",
        "데스크톱 펫 사용",
        "Activer la mascotte",
        "Включить питомца"
    ),
    e!(
        "宠物图片",
        "Pet image",
        "ペット画像",
        "펫 이미지",
        "Image de la mascotte",
        "Изображение питомца"
    ),
    e!("未选择", "Not selected", "未選択", "선택 안 됨", "Non sélectionné", "Не выбрано"),
    e!("选择…", "Choose…", "選択…", "선택…", "Choisir…", "Выбрать…"),
    e!("清除", "Clear", "クリア", "지우기", "Effacer", "Очистить"),
    e!(
        "支持 PNG/JPG。有透明通道直接使用；没有透明通道时按四角纯色自动抠背景。",
        "PNG/JPG supported. Transparency is used as-is; without it, the background is removed based on the corner colors.",
        "PNG/JPG に対応。透明チャンネルがあればそのまま使用し、なければ四隅の色を基準に背景を自動除去します。",
        "PNG/JPG 지원. 투명 채널이 있으면 그대로 사용하고, 없으면 네 모서리 색을 기준으로 배경을 자동 제거합니다.",
        "PNG/JPG pris en charge. La transparence est utilisée telle quelle ; sinon le fond est retiré d'après les coins.",
        "Поддерживаются PNG/JPG. Прозрачность используется как есть; иначе фон удаляется по цвету углов."
    ),
    e!(
        "尚未选择图片，宠物不会显示。",
        "No image selected yet, so the pet stays hidden.",
        "画像が未選択のため、ペットは表示されません。",
        "이미지를 선택하지 않아 펫이 표시되지 않습니다.",
        "Aucune image choisie : la mascotte reste masquée.",
        "Изображение не выбрано, питомец не показывается."
    ),
    e!(
        "动效来源",
        "Animation source",
        "アニメのソース",
        "애니메이션 소스",
        "Source d'animation",
        "Источник анимации"
    ),
    e!(
        "序列帧目录",
        "Frame folder",
        "連番画像フォルダー",
        "프레임 폴더",
        "Dossier d'images",
        "Папка кадров"
    ),
    e!(
        "含 PNG/JPG 的文件夹；react 子目录为点击反馈",
        "Folder with PNG/JPG; a react subfolder is the click reaction",
        "PNG/JPG を含むフォルダー。react サブフォルダーはクリック反応",
        "PNG/JPG가 있는 폴더. react 하위 폴더는 클릭 반응",
        "Dossier contenant PNG/JPG ; un sous-dossier react sert au clic",
        "Папка с PNG/JPG; подпапка react — реакция на клик"
    ),
    e!(
        "整张 sheet 图片路径",
        "Path to the full sprite sheet",
        "シート画像全体のパス",
        "전체 시트 이미지 경로",
        "Chemin de la planche complète",
        "Путь ко всему листу спрайтов"
    ),
    e!(
        "单帧尺寸",
        "Frame size",
        "1 フレームのサイズ",
        "프레임 크기",
        "Taille d'une image",
        "Размер кадра"
    ),
    e!(" 宽", " W", " 幅", " 너비", " L", " Ш"),
    e!(" 高", " H", " 高さ", " 높이", " H", " В"),
    e!("帧率", "Frame rate", "フレームレート", "프레임 속도", "Images/s", "Частота кадров"),
    e!(
        "自动：序列帧目录 > sprite sheet > 单图。序列帧按文件名自然排序循环播放；点击时若存在 react 子目录，会播放一次反馈动作。单帧尺寸填 0 表示自动。",
        "Auto: frame folder > sprite sheet > single image. Frames loop in natural filename order; if a react subfolder exists, one reaction clip plays on click. Frame size 0 means automatic.",
        "自動：連番フォルダー > スプライトシート > 単一画像。連番はファイル名の自然順でループし、react サブフォルダーがあればクリック時に反応を 1 回再生します。フレームサイズ 0 は自動です。",
        "자동: 프레임 폴더 > 스프라이트 시트 > 단일 이미지. 프레임은 파일명 자연 순서로 반복되며, react 하위 폴더가 있으면 클릭 시 반응 동작을 한 번 재생합니다. 프레임 크기 0은 자동입니다.",
        "Auto : dossier d'images > planche > image unique. Les images bouclent dans l'ordre naturel ; un sous-dossier react joue une réaction au clic. Taille 0 = automatique.",
        "Авто: папка кадров > лист спрайтов > одна картинка. Кадры идут в естественном порядке имён; при наличии react проигрывается реакция. Размер 0 — авто."
    ),
    e!(
        "自动去除纯色背景",
        "Auto-remove solid background",
        "単色背景を自動除去",
        "단색 배경 자동 제거",
        "Retirer automatiquement le fond uni",
        "Автоудаление однотонного фона"
    ),
    e!(
        "背景容差",
        "Background tolerance",
        "背景の許容差",
        "배경 허용 범위",
        "Tolérance du fond",
        "Допуск фона"
    ),
    e!(
        "容差越大，越接近背景色的边缘也会被抠掉；过高可能咬掉主体。",
        "Higher tolerance removes edges closer to the background color; too high may eat into the subject.",
        "許容差が大きいほど背景色に近い輪郭まで除去されます。高すぎると被写体を削ることがあります。",
        "허용 범위가 클수록 배경색에 가까운 가장자리까지 제거되며, 너무 높으면 피사체가 잘릴 수 있습니다.",
        "Une tolérance élevée retire les bords proches du fond ; trop élevée, elle ronge le sujet.",
        "Чем выше допуск, тем больше краёв удаляется; слишком высокий может повредить объект."
    ),
    e!(
        "眨眼动画",
        "Blink animation",
        "まばたきアニメ",
        "깜빡임 애니메이션",
        "Animation de clignement",
        "Анимация моргания"
    ),
    e!(
        "自动定位眼睛（未手动框选时）",
        "Auto-locate eyes (when not selected manually)",
        "目の位置を自動検出（手動選択なしの場合）",
        "눈 자동 찾기 (수동 지정 없을 때)",
        "Détection auto des yeux (sans sélection manuelle)",
        "Автопоиск глаз (без ручного выбора)"
    ),
    e!(
        "眨眼只改眼睛区域：上眼睑从上方盖下、下眼睑轻微上抬，身体和其余像素完全不动。自动定位在图片上半部找成对暗色区域；找不到时可以手动框选。",
        "Blinking only affects the eye area: the upper lid closes from above and the lower lid lifts slightly; the body stays untouched. Auto-locate pairs dark regions in the upper half; if it fails, select the eyes manually.",
        "まばたきは目元だけを変えます。上まぶたが上から閉じ、下まぶたが少し上がり、体や他のピクセルは動きません。自動検出は上半分の暗い対を探し、見つからない場合は手動で選択できます。",
        "깜빡임은 눈 영역만 바꿉니다. 위 눈꺼풀이 위에서 내려오고 아래 눈꺼풀이 살짝 올라가며 몸과 나머지 픽셀은 그대로입니다. 자동 찾기는 상반부의 어두운 쌍을 찾고, 실패하면 직접 지정할 수 있습니다.",
        "Le clignement ne touche que les yeux : la paupière supérieure descend, l'inférieure remonte légèrement, le corps reste intact. La détection cherche des paires sombres en haut ; sinon sélectionnez manuellement.",
        "Моргание меняет только область глаз: верхнее веко опускается, нижнее чуть поднимается, тело не меняется. Автопоиск ищет тёмные пары в верхней половине; если не нашёл — выберите вручную."
    ),
    e!(
        "显示高度",
        "Display height",
        "表示高さ",
        "표시 높이",
        "Hauteur d'affichage",
        "Высота отображения"
    ),
    e!(
        "点击提示语",
        "Click messages",
        "クリック時のセリフ",
        "클릭 시 문구",
        "Messages au clic",
        "Фразы при клике"
    ),
    e!("每行一条", "One per line", "1 行に 1 件", "한 줄에 하나", "Une par ligne", "По одной в строке"),
    e!(
        "点击宠物时随机显示一条，不连续重复；留空则点击不弹提示。",
        "One message is shown at random on click without immediate repeats; leave empty for no messages.",
        "クリック時に 1 件をランダム表示し、連続で同じものは出しません。空なら表示しません。",
        "클릭 시 하나를 무작위로 표시하며 연속 반복하지 않습니다. 비우면 표시하지 않습니다.",
        "Un message au hasard au clic, sans répétition immédiate ; vide = aucun message.",
        "При клике показывается случайная фраза без повторов подряд; пусто — без фраз."
    ),
    e!(
        "久坐打瞌睡",
        "Doze when idle",
        "長時間でうとうと",
        "장시간 유휴 시 졸기",
        "Somnoler si inactif",
        "Дремать при простое"
    ),
    e!(
        "空闲时漫游",
        "Wander when idle",
        "アイドル時に散歩",
        "유휴 시 배회",
        "Flâner si inactif",
        "Гулять при простое"
    ),
    e!(
        "三分钟没有点击或拖动后闭眼打瞌睡，点一下唤醒；漫游会在工作区内缓慢移动，拖动或弹出提示时自动暂停。",
        "After three minutes without clicks or drags it closes its eyes; click to wake. Wandering moves slowly within the work area and pauses while dragging or showing a message.",
        "3 分間クリックやドラッグがないと目を閉じてうとうとし、クリックで起きます。散歩は作業領域内をゆっくり移動し、ドラッグやセリフ表示中は止まります。",
        "3분 동안 클릭이나 드래그가 없으면 눈을 감고 졸며, 클릭하면 깨어납니다. 배회는 작업 영역 안을 천천히 움직이고 드래그나 문구 표시 중에는 멈춥니다.",
        "Après trois minutes sans clic ni glisser, elle ferme les yeux ; cliquez pour la réveiller. La flânerie se déplace lentement et s'arrête pendant un glisser ou un message.",
        "Через три минуты без кликов и перетаскиваний питомец засыпает; клик будит. Прогулка медленно идёт по рабочей области и паузится при перетаскивании или фразе."
    ),
    e!(
        "动作脚本",
        "Action script",
        "アクションスクリプト",
        "동작 스크립트",
        "Script d'actions",
        "Сценарий действий"
    ),
    e!(
        "TOML 路径；留空只用内置点击反馈",
        "TOML path; empty uses the built-in click reaction",
        "TOML のパス。空なら内蔵のクリック反応のみ",
        "TOML 경로. 비우면 내장 클릭 반응만 사용",
        "Chemin TOML ; vide = réaction intégrée",
        "Путь TOML; пусто — встроенная реакция"
    ),
    e!(
        "动作脚本按关键帧描述缩放/倾斜/位移，点击时随机播放一个；文件格式示例：[[actions]] name=\"点头\"，随后 [[actions.keyframes]] t/angle/dx/dy 各帧。",
        "Action scripts describe scale/tilt/offset keyframes and play one at random on click; example: [[actions]] name=\"Nod\", then [[actions.keyframes]] with t/angle/dx/dy.",
        "アクションは拡大縮小・傾き・移動のキーフレームで記述し、クリック時に 1 つをランダム再生します。例：[[actions]] name=\"うなずき\"、続いて [[actions.keyframes]] に t/angle/dx/dy。",
        "동작 스크립트는 크기/기울기/이동 키프레임을 기술하며 클릭 시 하나를 무작위 재생합니다. 예: [[actions]] name=\"끄덕임\", 이어서 [[actions.keyframes]]에 t/angle/dx/dy.",
        "Les scripts décrivent des images clés d'échelle/inclinaison/décalage et en jouent un au hasard ; ex. : [[actions]] name=\"Hochement\", puis [[actions.keyframes]] t/angle/dx/dy.",
        "Сценарии описывают ключевые кадры масштаба/наклона/смещения и проигрывают один случайно; пример: [[actions]] name=\"Кивок\", затем [[actions.keyframes]] t/angle/dx/dy."
    ),
    e!(
        "到期时由宠物提醒",
        "Let the pet announce due items",
        "期限をペットが通知",
        "기한 알림을 펫이 표시",
        "La mascotte annonce les échéances",
        "Питомец сообщает о сроках"
    ),
    e!(
        "宠物可用时到期提醒完全由宠物气泡承接；宠物关闭、图片加载失败或窗口创建失败时才回退托盘气泡。全屏/演示/锁屏期间排队，恢复后合并提示一次。",
        "When the pet is available it handles due reminders entirely; only if the pet is off or fails to load does it fall back to tray balloons. While fullscreen/presenting/locked it queues and merges into one notice.",
        "ペットが利用可能なときは期限通知をペットの吹き出しが担当します。ペット無効・画像読込失敗・ウィンドウ作成失敗時のみトレイ通知に戻ります。全画面/プレゼン/ロック中は待機し、復帰後に 1 回にまとめます。",
        "펫을 사용할 수 있으면 기한 알림을 펫 말풍선이 담당합니다. 펫이 꺼졌거나 이미지 로드/창 생성에 실패할 때만 트레이 풍선으로 대체합니다. 전체 화면/발표/잠금 중에는 대기 후 한 번에 알립니다.",
        "Quand la mascotte est disponible, elle gère les rappels ; sinon retour aux bulles de la zone de notification. En plein écran/présentation/verrouillé, les rappels sont mis en file puis regroupés.",
        "Если питомец доступен, напоминания показывает его облачко; иначе — уведомление в трее. В полноэкранном режиме/презентации/блокировке копится и показывается один раз."
    ),
    e!("位置", "Position", "位置", "위치", "Position", "Положение"),
    e!(
        "回到默认位置",
        "Reset position",
        "既定の位置に戻す",
        "기본 위치로",
        "Position par défaut",
        "Сбросить положение"
    ),
    e!(
        "拖动宠物即可移动，位置自动记住",
        "Drag the pet to move it; position is saved automatically",
        "ペットをドラッグして移動できます。位置は自動で記憶されます",
        "펫을 끌어 이동할 수 있으며 위치는 자동 저장됩니다",
        "Faites glisser la mascotte ; sa position est mémorisée",
        "Перетащите питомца; положение сохраняется"
    ),
    e!(
        "右键宠物：安静 1 小时 / 查看待办 / 隐藏宠物 / 打开设置。",
        "Right-click the pet: quiet for 1 hour / view ToDos / hide pet / open settings.",
        "ペットを右クリック：1 時間静かに / ToDo を見る / ペットを隠す / 設定を開く。",
        "펫 우클릭: 1시간 조용히 / 할 일 보기 / 펫 숨기기 / 설정 열기.",
        "Clic droit sur la mascotte : silencieux 1 h / voir les ToDo / masquer / ouvrir les réglages.",
        "Правый клик по питомцу: тихо на 1 час / задачи / скрыть / настройки."
    ),
    e!(
        "眼睛区域",
        "Eye area",
        "目の領域",
        "눈 영역",
        "Zone des yeux",
        "Область глаз"
    ),
    e!(
        "手动框选（左+右）",
        "Manual (left + right)",
        "手動選択（左右）",
        "수동 지정 (좌+우)",
        "Manuel (gauche + droite)",
        "Вручную (левый + правый)"
    ),
    e!(
        "手动框选（1 只）",
        "Manual (1 eye)",
        "手動選択（片目）",
        "수동 지정 (한쪽)",
        "Manuel (1 œil)",
        "Вручную (один глаз)"
    ),
    e!("旧整体框", "Legacy box", "旧一括枠", "이전 전체 영역", "Ancien cadre", "Старая рамка"),
    e!(
        "自动定位",
        "Auto-located",
        "自動検出",
        "자동 찾기",
        "Détection auto",
        "Автопоиск"
    ),
    e!("未定位", "Not located", "未検出", "찾지 못함", "Non détecté", "Не найдено"),
    e!(
        "恢复自动定位",
        "Restore auto-locate",
        "自動検出に戻す",
        "자동 찾기로 복원",
        "Rétablir la détection",
        "Вернуть автопоиск"
    ),
    e!("左", "Left", "左", "왼쪽", "Gauche", "Левый"),
    e!("右", "Right", "右", "오른쪽", "Droite", "Правый"),
    e!(
        "{}: {}%, {}%",
        "{}: {}%, {}%",
        "{}: {}%, {}%",
        "{}: {}%, {}%",
        "{} : {} %, {} %",
        "{}: {}%, {}%"
    ),
    e!(
        "{}%, {}%",
        "{}%, {}%",
        "{}%, {}%",
        "{}%, {}%",
        "{} %, {} %",
        "{}%, {}%"
    ),
    e!(
        "预览加载失败：{}",
        "Preview failed to load: {}",
        "プレビューの読み込みに失敗：{}",
        "미리보기 로드 실패: {}",
        "Échec du chargement de l'aperçu : {}",
        "Не удалось загрузить предпросмотр: {}"
    ),
    e!(
        "在图片左半边拖拽框左眼、右半边拖拽框右眼（可只框一只）；手动优先于自动定位。旧的整体眼睛框仍会按中点自动拆成左右眼。点「恢复自动定位」清空手动结果；自动定位失败且没有手动框选时不会眨眼。",
        "Drag on the left half to select the left eye and the right half for the right eye (one is fine); manual selection wins over auto. A legacy whole-eye box is split at the midpoint. \"Restore auto-locate\" clears manual boxes; with no auto result and no manual boxes, blinking is disabled.",
        "画像の左半分をドラッグして左目、右半分で右目を選択します（片方だけでも可）。手動が自動より優先されます。旧一括枠は中点で左右に分割されます。「自動検出に戻す」で手動結果を消去。自動検出も手動選択もない場合はまばたきしません。",
        "이미지 왼쪽 절반을 끌어 왼쪽 눈, 오른쪽 절반을 끌어 오른쪽 눈을 지정합니다(하나만 가능). 수동 지정이 자동보다 우선합니다. 이전 전체 영역은 중앙에서 좌우로 나뉩니다. '자동 찾기로 복원'은 수동 결과를 지웁니다. 자동 결과도 수동 지정도 없으면 깜빡이지 않습니다.",
        "Faites glisser sur la moitié gauche pour l'œil gauche, la droite pour l'œil droit (un seul suffit) ; le manuel prime sur l'auto. Un ancien cadre global est scindé au milieu. « Rétablir la détection » efface le manuel ; sans résultat ni sélection, pas de clignement.",
        "Тяните по левой половине для левого глаза, по правой — для правого (можно один). Ручной выбор важнее автопоиска. Старая общая рамка делится пополам. «Вернуть автопоиск» очищает ручные рамки; без них и без авто моргания нет."
    ),
    // ── 设置页：到期提醒 ────────────────────────────────────────────────
    e!(
        "到期提醒",
        "Due reminders",
        "期限リマインダー",
        "기한 알림",
        "Rappels d'échéance",
        "Напоминания о сроках"
    ),
    e!(
        "启用到期提醒",
        "Enable due reminders",
        "期限リマインダーを有効化",
        "기한 알림 사용",
        "Activer les rappels",
        "Включить напоминания"
    ),
    e!(
        "到期提醒方式",
        "Reminder method",
        "リマインダー方法",
        "알림 방식",
        "Méthode de rappel",
        "Способ напоминания"
    ),
    e!(
        "自动：到期时弹托盘气泡，多项同时到期合并成一条；总是：同样弹托盘气泡（调试用）；不弹气泡：只保留盒内到期标识。",
        "Auto: show a tray balloon on due, merging simultaneous items; Always: same balloon (debug); Off: only mark items in the box.",
        "自動：期限時にトレイ通知を出し、同時刻の項目は 1 件にまとめます。常に：同じくトレイ通知（デバッグ用）。通知なし：ボックス内の期限表示のみ。",
        "자동: 기한 시 트레이 풍선을 표시하고 동시 항목은 하나로 합칩니다. 항상: 같은 풍선(디버그). 알림 없음: 박스 안 기한 표시만.",
        "Auto : bulle de notification à l'échéance, regroupée ; Toujours : même bulle (débogage) ; Aucune : seulement la marque dans la boîte.",
        "Авто: уведомление в трее, одновременные пункты объединяются; Всегда: то же (отладка); Без уведомлений: только отметка в блоке."
    ),
    e!(
        "每日提醒时刻",
        "Daily reminder time",
        "毎日のリマインド時刻",
        "매일 알림 시각",
        "Heure quotidienne",
        "Ежедневное время"
    ),
    e!(" 时", " h", " 時", " 시", " h", " ч"),
    e!(" 分", " min", " 分", " 분", " min", " мин"),
    e!(
        "提前提醒",
        "Early reminder",
        "事前リマインド",
        "미리 알림",
        "Rappel anticipé",
        "Заблаговременное напоминание"
    ),
    e!(" 分钟", " min", " 分", " 분", " min", " мин"),
    e!(
        "稍后提醒",
        "Snooze",
        "後で通知",
        "나중에 알림",
        "Rappel différé",
        "Отложить"
    ),
    e!(
        "只设日期的待办在「每日提醒时刻」提醒；「提前提醒」是新建到期时间的默认提前量。",
        "Date-only ToDos remind at the daily time; the early reminder is the default lead for new due times.",
        "日付のみの ToDo は「毎日のリマインド時刻」に通知し、「事前リマインド」は新しい期限の既定の前倒し量です。",
        "날짜만 있는 할 일은 '매일 알림 시각'에 알리며, '미리 알림'은 새 기한의 기본 사전 시간입니다.",
        "Les ToDo sans heure rappellent à l'heure quotidienne ; le rappel anticipé est la valeur par défaut des nouvelles échéances.",
        "Задачи только с датой напоминают в ежедневное время; раннее напоминание — значение по умолчанию для новых сроков."
    ),
    // ── 设置页：通用 ────────────────────────────────────────────────────
    e!("启动", "Startup", "起動", "시작", "Démarrage", "Запуск"),
    e!(
        "开机自动启动",
        "Start with Windows",
        "Windows 起動時に開始",
        "Windows 시작 시 실행",
        "Lancer avec Windows",
        "Запускать при входе"
    ),
    e!(
        "显示桌面整理层",
        "Show desktop layer",
        "デスクトップ整理レイヤーを表示",
        "데스크톱 정리 레이어 표시",
        "Afficher la couche de bureau",
        "Показывать слой рабочего стола"
    ),
    e!(
        "输出调试日志",
        "Write debug logs",
        "デバッグログを出力",
        "디버그 로그 출력",
        "Journal de débogage",
        "Отладочные логи"
    ),
    e!(
        "启动延迟",
        "Launch delay",
        "起動遅延",
        "시작 지연",
        "Délai au démarrage",
        "Задержка запуска"
    ),
    e!(" 秒", " s", " 秒", " 초", " s", " с"),
    e!("0 = 关闭", "0 = off", "0 = オフ", "0 = 끔", "0 = désactivé", "0 = выкл."),
    e!(
        "仅开机自启生效：先等桌面（Progman/DefView/任务栏）稳定就绪，再延迟这么久启动，避免登录瞬间抢图标层。",
        "Only applies to autostart: wait for the desktop (Progman/DefView/taskbar) to settle, then wait this long before starting, avoiding icon-layer races at sign-in.",
        "自動起動時のみ有効：デスクトップ（Progman/DefView/タスクバー）が安定してから、この時間だけ遅れて起動し、ログイン直後のアイコン層の取り合いを避けます。",
        "자동 시작에만 적용됩니다. 데스크톱(Progman/DefView/작업 표시줄)이 안정된 뒤 이 시간만큼 기다렸다가 시작하여 로그인 직후 아이콘 레이어 충돌을 피합니다.",
        "S'applique à l'autostart : attendre que le bureau (Progman/DefView/barre des tâches) soit stable, puis ce délai, pour éviter la course sur la couche d'icônes à l'ouverture de session.",
        "Только для автозапуска: дождаться стабилизации рабочего стола (Progman/DefView/панель задач) и подождать указанное время, чтобы не перехватывать слой значков сразу после входа."
    ),
    e!(
        "数据位置",
        "Data location",
        "データの場所",
        "데이터 위치",
        "Emplacement des données",
        "Расположение данных"
    ),
    e!("配置文件：{}", "Config file: {}", "設定ファイル：{}", "설정 파일: {}", "Fichier de config : {}", "Конфигурация: {}"),
    e!("数据目录：{}", "Data folder: {}", "データフォルダー：{}", "데이터 폴더: {}", "Dossier de données : {}", "Папка данных: {}"),
    e!("日志目录：{}", "Log folder: {}", "ログフォルダー：{}", "로그 폴더: {}", "Dossier des journaux : {}", "Папка журналов: {}"),
    e!("语言", "Language", "言語", "언어", "Langue", "Язык"),
    e!(
        "界面语言",
        "Interface language",
        "表示言語",
        "인터페이스 언어",
        "Langue de l'interface",
        "Язык интерфейса"
    ),
    e!(
        "跟随系统",
        "Follow system",
        "システムに従う",
        "시스템 설정 따르기",
        "Suivre le système",
        "Как в системе"
    ),
    e!(
        "选择「跟随系统」时按 Windows 显示语言自动匹配；切换后立即生效。",
        "Follow system matches the Windows display language; changes apply immediately.",
        "「システムに従う」は Windows の表示言語に合わせます。切り替えはすぐ反映されます。",
        "'시스템 설정 따르기'는 Windows 표시 언어를 따릅니다. 변경은 즉시 적용됩니다.",
        "« Suivre le système » utilise la langue d'affichage de Windows ; l'effet est immédiat.",
        "«Как в системе» берёт язык Windows; изменения применяются сразу."
    ),
    // ── 设置页：快捷键 ──────────────────────────────────────────────────
    e!("启动台", "Launcher", "ランチャー", "런처", "Lanceur", "Лаунчер"),
    e!(
        "启动台铺满工作区、不遮挡任务栏；也可通过托盘菜单「启动台」打开。",
        "The launcher fills the work area and never covers the taskbar; it also opens from the tray menu.",
        "ランチャーは作業領域いっぱいに表示され、タスクバーを覆いません。トレイメニューの「ランチャー」からも開けます。",
        "런처는 작업 영역을 채우고 작업 표시줄을 가리지 않습니다. 트레이 메뉴에서도 열 수 있습니다.",
        "Le lanceur remplit la zone de travail sans couvrir la barre des tâches ; il s'ouvre aussi depuis le menu de la zone de notification.",
        "Лаунчер занимает рабочую область и не перекрывает панель задач; открывается и из меню в трее."
    ),
    e!(
        "合并重复项",
        "Merge duplicates",
        "重複をまとめる",
        "중복 병합",
        "Fusionner les doublons",
        "Объединять дубликаты"
    ),
    e!(
        "按目标程序与参数判断，32/64 位不会合并；关闭后恢复全量列出。",
        "Matched by target program and arguments; 32/64-bit variants stay separate. Turning it off lists everything.",
        "対象プログラムと引数で判定し、32/64 ビットは統合しません。オフにすると全件表示に戻ります。",
        "대상 프로그램과 인수로 판단하며 32/64비트는 병합하지 않습니다. 끄면 전체 목록으로 돌아갑니다.",
        "Comparaison par programme cible et arguments ; les variantes 32/64 bits restent séparées. Désactivé, tout est listé.",
        "Сравнение по целевой программе и аргументам; 32/64-битные версии не объединяются. При отключении показывается всё."
    ),
    e!(
        "只显示应用入口（隐藏组件与子功能）",
        "Show app entries only (hide components)",
        "アプリ本体のみ表示（コンポーネントを隠す）",
        "앱 항목만 표시 (구성 요소 숨김)",
        "Afficher uniquement les applications",
        "Только приложения (скрыть компоненты)"
    ),
    e!(
        "隐藏安装程序 / 设置 / 日志等组件，以及同一应用目录下的子功能；关闭后显示全部条目。",
        "Hides installers, settings, logs and sub-tools under the same app folder; turning it off shows everything.",
        "インストーラー・設定・ログなどのコンポーネントや、同じアプリフォルダー内のサブ機能を隠します。オフにすると全件表示します。",
        "설치 프로그램, 설정, 로그 등 구성 요소와 같은 앱 폴더의 하위 기능을 숨깁니다. 끄면 모든 항목이 표시됩니다.",
        "Masque les programmes d'installation, réglages, journaux et sous-outils d'un même dossier ; désactivé, tout s'affiche.",
        "Скрывает установщики, настройки, журналы и подпрограммы в папке приложения; при отключении показывается всё."
    ),
    e!(
        "已手动隐藏 {} 项：",
        "{} manually hidden:",
        "手動で非表示にした項目 {} 件：",
        "수동으로 숨긴 항목 {}개:",
        "{} éléments masqués manuellement :",
        "Скрыто вручную: {}"
    ),
    e!("恢复", "Restore", "復元", "복원", "Restaurer", "Восстановить"),
    e!(
        "全部恢复",
        "Restore all",
        "すべて復元",
        "모두 복원",
        "Tout restaurer",
        "Восстановить всё"
    ),
    e!(
        "全部快捷键",
        "All hotkeys",
        "すべてのショートカット",
        "모든 단축키",
        "Tous les raccourcis",
        "Все горячие клавиши"
    ),
    e!(
        "唤出/恢复剪贴板盒（关闭状态会自动重开）",
        "Show/restore the clipboard box (reopens if closed)",
        "クリップボードボックスを呼び出す/復元（閉じていれば再度開く）",
        "클립보드 박스 호출/복원 (닫혀 있으면 다시 열림)",
        "Afficher/restaurer la boîte presse-papiers (rouvre si fermée)",
        "Показать/восстановить блок буфера (откроется заново)"
    ),
    e!(
        "打开/关闭全屏启动台（可在上方修改）",
        "Open/close the full-screen launcher (editable above)",
        "全画面ランチャーを開く/閉じる（上で変更可）",
        "전체 화면 런처 열기/닫기 (위에서 변경 가능)",
        "Ouvrir/fermer le lanceur plein écran (modifiable ci-dessus)",
        "Открыть/закрыть полноэкранный лаунчер (меняется выше)"
    ),
    e!(
        "移动选中项；Enter 打开，Esc 退出",
        "Move selection; Enter opens, Esc exits",
        "選択項目を移動。Enter で開く、Esc で終了",
        "선택 항목 이동. Enter 열기, Esc 종료",
        "Déplacer la sélection ; Entrée ouvre, Échap quitte",
        "Перемещение выбора; Enter — открыть, Esc — выход"
    ),
    e!(
        "按应用名 / 文件名过滤",
        "Filter by app / file name",
        "アプリ名 / ファイル名で絞り込み",
        "앱/파일 이름으로 필터",
        "Filtrer par nom d'app / de fichier",
        "Фильтр по имени приложения/файла"
    ),
    e!(
        "复制该条记录回剪贴板",
        "Copy the entry back to the clipboard",
        "その項目をクリップボードへコピー",
        "해당 항목을 클립보드로 복사",
        "Recopier l'entrée dans le presse-papiers",
        "Скопировать запись в буфер"
    ),
    e!(
        "粘贴该条记录到前台窗口",
        "Paste the entry into the active window",
        "その項目を前面ウィンドウへ貼り付け",
        "해당 항목을 활성 창에 붙여넣기",
        "Coller l'entrée dans la fenêtre active",
        "Вставить запись в активное окно"
    ),
    e!(
        "置顶或删除单条记录",
        "Pin or delete a single entry",
        "1 件をピン留めまたは削除",
        "항목 하나 고정 또는 삭제",
        "Épingler ou supprimer une entrée",
        "Закрепить или удалить запись"
    ),
    e!(
        "撤销粘贴到桌面的文件移动",
        "Undo file moves made by pasting to the desktop",
        "デスクトップへの貼り付けで行った移動を元に戻す",
        "데스크톱에 붙여넣어 이동한 파일 되돌리기",
        "Annuler les déplacements de fichiers par collage",
        "Отменить перемещение файлов при вставке на рабочий стол"
    ),
    e!(
        "打开文件/文件夹",
        "Open file/folder",
        "ファイル/フォルダーを開く",
        "파일/폴더 열기",
        "Ouvrir le fichier/dossier",
        "Открыть файл/папку"
    ),
    e!(
        "打开、剪切、复制、删除、属性、移出盒子",
        "Open, cut, copy, delete, properties, remove from box",
        "開く・切り取り・コピー・削除・プロパティ・ボックスから出す",
        "열기, 잘라내기, 복사, 삭제, 속성, 박스에서 빼기",
        "Ouvrir, couper, copier, supprimer, propriétés, retirer de la boîte",
        "Открыть, вырезать, копировать, удалить, свойства, убрать из блока"
    ),
    e!(
        "重命名、配色、折叠、锁定、排序、删除",
        "Rename, color, collapse, lock, sort, delete",
        "名前変更・配色・折りたたみ・ロック・並べ替え・削除",
        "이름 변경, 색상, 접기, 잠금, 정렬, 삭제",
        "Renommer, couleur, replier, verrouiller, trier, supprimer",
        "Переименовать, цвет, свернуть, закрепить, сортировка, удалить"
    ),
    e!(
        "重命名盒子",
        "Rename the box",
        "ボックスの名前を変更",
        "박스 이름 변경",
        "Renommer la boîte",
        "Переименовать блок"
    ),
    e!(
        "显示剪贴板盒",
        "Show clipboard box",
        "クリップボードボックスを表示",
        "클립보드 박스 표시",
        "Afficher la boîte presse-papiers",
        "Показать блок буфера обмена"
    ),
    e!(
        "显示/隐藏整理层、暂停记录、设置、新建盒子、退出",
        "Show/hide layer, pause capture, settings, new box, exit",
        "整理レイヤーの表示/非表示・記録の一時停止・設定・新規ボックス・終了",
        "정리 레이어 표시/숨기기, 기록 일시정지, 설정, 새 박스, 종료",
        "Afficher/masquer la couche, pause, réglages, nouvelle boîte, quitter",
        "Слой, пауза записи, настройки, новый блок, выход"
    ),
    e!(
        "启动台内方向键",
        "Arrow keys in launcher",
        "ランチャー内の矢印キー",
        "런처 방향키",
        "Flèches dans le lanceur",
        "Стрелки в лаунчере"
    ),
    e!(
        "启动台内输入",
        "Typing in launcher",
        "ランチャー内の入力",
        "런처 입력",
        "Saisie dans le lanceur",
        "Ввод в лаунчере"
    ),
    e!("盒子内左键", "Left-click in box", "ボックス内の左クリック", "박스 왼쪽 클릭", "Clic gauche dans la boîte", "Левый клик в блоке"),
    e!("盒子内双击", "Double-click in box", "ボックス内のダブルクリック", "박스 더블클릭", "Double-clic dans la boîte", "Двойной клик в блоке"),
    e!("顶 / 删", "Pin / delete", "ピン / 削除", "고정 / 삭제", "Épingler / suppr.", "Закрепить / удалить"),
    e!("双击图标", "Double-click icon", "アイコンをダブルクリック", "아이콘 더블클릭", "Double-clic sur l'icône", "Двойной клик по значку"),
    e!("右键图标", "Right-click icon", "アイコンを右クリック", "아이콘 우클릭", "Clic droit sur l'icône", "Правый клик по значку"),
    e!("右键盒子", "Right-click box", "ボックスを右クリック", "박스 우클릭", "Clic droit sur la boîte", "Правый клик по блоку"),
    e!(
        "双击盒子标题",
        "Double-click box title",
        "ボックスのタイトルをダブルクリック",
        "박스 제목 더블클릭",
        "Double-clic sur le titre de la boîte",
        "Двойной клик по заголовку блока"
    ),
    e!("托盘左键", "Tray left-click", "トレイを左クリック", "트레이 왼쪽 클릭", "Clic gauche sur la zone de notification", "Левый клик в трее"),
    e!("托盘右键", "Tray right-click", "トレイを右クリック", "트레이 우클릭", "Clic droit sur la zone de notification", "Правый клик в трее"),
    e!(
        "热键冲突：剪贴板与启动台热键相同。剪贴板先注册，启动台热键会静默失效；请在「剪贴板」或「快捷键」中改成不同组合。",
        "Hotkey conflict: clipboard and launcher use the same combination. The clipboard registers first, so the launcher hotkey silently fails; change one in Clipboard or Hotkeys.",
        "ホットキーの衝突：クリップボードとランチャーが同じ組み合わせです。クリップボードが先に登録され、ランチャーのキーは無効になります。「クリップボード」または「ショートカット」で別の組み合わせに変更してください。",
        "단축키 충돌: 클립보드와 런처가 같은 조합입니다. 클립보드가 먼저 등록되어 런처 단축키가 조용히 실패합니다. '클립보드' 또는 '단축키'에서 다른 조합으로 바꾸세요.",
        "Conflit de raccourcis : presse-papiers et lanceur utilisent la même combinaison. Le presse-papiers s'enregistre d'abord ; changez l'un dans Presse-papiers ou Raccourcis.",
        "Конфликт: буфер обмена и лаунчер используют одну комбинацию. Буфер регистрируется первым, поэтому клавиша лаунчера не работает. Смените её в разделе «Буфер обмена» или «Горячие клавиши»."
    ),
    e!(
        "格式无效：需包含一个字母/数字/F1-F24，例如 Ctrl+Shift+V",
        "Invalid format: needs a letter/digit/F1-F24, e.g. Ctrl+Shift+V",
        "形式が正しくありません。英字/数字/F1-F24 が必要です（例：Ctrl+Shift+V）",
        "형식이 잘못되었습니다. 문자/숫자/F1-F24가 필요합니다(예: Ctrl+Shift+V)",
        "Format invalide : une lettre/chiffre/F1-F24 est requise, ex. Ctrl+Shift+V",
        "Неверный формат: нужна буква/цифра/F1-F24, напр. Ctrl+Shift+V"
    ),
    e!(
        "与另一项热键完全相同：剪贴板先注册、启动台后注册，启动台热键会静默失效；请改成不同组合",
        "Identical to the other hotkey: the clipboard registers first, so the launcher hotkey silently fails; choose a different combination",
        "もう一方のキーと同一です。クリップボードが先に登録されるため、ランチャーのキーは無効になります。別の組み合わせにしてください",
        "다른 단축키와 같습니다. 클립보드가 먼저 등록되어 런처 단축키가 조용히 실패합니다. 다른 조합으로 바꾸세요",
        "Identique à l'autre raccourci : le presse-papiers s'enregistre d'abord, le lanceur échoue silencieusement ; choisissez une autre combinaison",
        "Совпадает с другой клавишей: буфер регистрируется первым, клавиша лаунчера не работает; выберите другую комбинацию"
    ),
    e!(
        "必须包含至少一个修饰键（Ctrl/Alt/Shift/Win），否则会抢占全局按键",
        "Must include at least one modifier (Ctrl/Alt/Shift/Win); otherwise it would capture global keys",
        "修飾キー（Ctrl/Alt/Shift/Win）が最低 1 つ必要です。ないとグローバルキーを奪います",
        "보조키(Ctrl/Alt/Shift/Win)가 하나 이상 필요합니다. 없으면 전역 키를 가로챕니다",
        "Au moins un modificateur (Ctrl/Alt/Shift/Win) est requis, sinon les touches globales sont capturées",
        "Нужен хотя бы один модификатор (Ctrl/Alt/Shift/Win), иначе перехватываются глобальные клавиши"
    ),
    e!(
        "与系统 Win+D（显示桌面）冲突，该组合由系统保留，无法注册",
        "Conflicts with system Win+D (show desktop); the combination is reserved and cannot be registered",
        "システムの Win+D（デスクトップ表示）と衝突します。この組み合わせは予約済みで登録できません",
        "시스템 Win+D(바탕 화면 표시)와 충돌합니다. 예약된 조합이라 등록할 수 없습니다",
        "Conflit avec Win+D (afficher le bureau) ; combinaison réservée par le système",
        "Конфликт с системным Win+D (показать рабочий стол); комбинация зарезервирована"
    ),
    e!(
        "与空格预览钩子冲突：请加入 Ctrl 或 Alt 修饰键",
        "Conflicts with the space-preview hook: add Ctrl or Alt",
        "スペースプレビューのフックと衝突します。Ctrl か Alt を追加してください",
        "스페이스 미리보기 후크와 충돌합니다. Ctrl 또는 Alt를 추가하세요",
        "Conflit avec l'aperçu par espace : ajoutez Ctrl ou Alt",
        "Конфликт с предпросмотром по пробелу: добавьте Ctrl или Alt"
    ),
    e!("冲突", "Conflict", "衝突", "충돌", "Conflit", "Конфликт"),
    // ── 设置窗口 ────────────────────────────────────────────────────────
    e!("设置", "Settings", "設定", "설정", "Réglages", "Настройки"),
    e!(
        "修改即时保存",
        "Changes save instantly",
        "変更はすぐ保存されます",
        "변경 사항은 즉시 저장됩니다",
        "Modifications enregistrées aussitôt",
        "Изменения сохраняются сразу"
    ),
    e!(
        "DeskNeat · 设置",
        "DeskNeat · Settings",
        "DeskNeat · 設定",
        "DeskNeat · 설정",
        "DeskNeat · Réglages",
        "DeskNeat · Настройки"
    ),
    // ── 枚举显示名 ──────────────────────────────────────────────────────
    e!("浅色", "Light", "ライト", "라이트", "Clair", "Светлая"),
    e!("深色", "Dark", "ダーク", "다크", "Sombre", "Тёмная"),
    e!("自动", "Auto", "自動", "자동", "Auto", "Авто"),
    e!("文件盒子", "File box", "ファイルボックス", "파일 박스", "Boîte fichiers", "Блок файлов"),
    e!("目录盒子", "Folder box", "フォルダーボックス", "폴더 박스", "Boîte dossiers", "Блок папок"),
    e!("不归类", "Don't sort", "分類しない", "분류 안 함", "Ne pas classer", "Не сортировать"),
    e!("名称", "Name", "名前", "이름", "Nom", "Имя"),
    e!("类型", "Type", "種類", "종류", "Type", "Тип"),
    e!("修改时间", "Modified", "更新日時", "수정한 날짜", "Modifié le", "Изменено"),
    e!("交换位置", "Swap", "入れ替え", "교체", "Échanger", "Обмен"),
    e!("生成新盒子", "New box", "新規ボックス", "새 박스", "Nouvelle boîte", "Новый блок"),
    e!("一次", "Once", "1 回", "한 번", "Une fois", "Один раз"),
    e!("每天", "Daily", "毎日", "매일", "Chaque jour", "Ежедневно"),
    e!("工作日", "Weekdays", "平日", "평일", "Jours ouvrés", "По будням"),
    e!("周期", "Interval", "周期", "주기", "Intervalle", "Интервал"),
    e!("手动", "Manual", "手動", "수동", "Manuel", "Вручную"),
    e!("未完成优先", "Unfinished first", "未完了を優先", "미완료 우선", "Non terminés d'abord", "Сначала незавершённые"),
    e!("图标", "Icon", "アイコン", "아이콘", "Icône", "Значки"),
    e!("列表", "List", "リスト", "목록", "Liste", "Список"),
    e!("缩略图", "Thumbnails", "サムネイル", "썸네일", "Vignettes", "Миниатюры"),
    e!("数字", "Digital", "デジタル", "디지털", "Numérique", "Цифровые"),
    e!("指针", "Analog", "アナログ", "아날로그", "Analogique", "Аналоговые"),
    e!("翻页钟", "Flip clock", "パタパタ時計", "플립 시계", "Horloge à palettes", "Перекидные"),
    e!("简约", "Minimal", "ミニマル", "미니멀", "Minimal", "Минимализм"),
    e!("经典", "Classic", "クラシック", "클래식", "Classique", "Классика"),
    e!("卡通", "Cartoon", "カートゥーン", "카툰", "Cartoon", "Мультяшный"),
    e!(
        "水墨风",
        "Ink wash",
        "水墨画",
        "수묵화",
        "Lavis d'encre",
        "Тушь"
    ),
    e!(
        "十二时辰",
        "Twelve shichen",
        "十二時辰",
        "십이시진",
        "Douze shichen",
        "Двенадцать шичэней"
    ),
    e!("科技风", "Tech", "テック", "테크", "Techno", "Техно"),
    e!("木质", "Wood", "木目", "나무", "Bois", "Дерево"),
    e!("皮革", "Leather", "レザー", "가죽", "Cuir", "Кожа"),
    e!("拉丝金属", "Brushed metal", "ヘアライン金属", "브러시드 메탈", "Métal brossé", "Шлифованный металл"),
    e!("玻璃", "Glass", "ガラス", "유리", "Verre", "Стекло"),
    e!("纸质", "Paper", "紙", "종이", "Papier", "Бумага"),
    e!("霓虹", "Neon", "ネオン", "네온", "Néon", "Неон"),
    e!("阴阳鱼", "Yin-yang", "陰陽", "음양", "Yin-yang", "Инь-ян"),
    e!("跟随材质", "Match material", "素材に合わせる", "재질 따르기", "Selon la matière", "По материалу"),
    e!("罗马数字", "Roman numerals", "ローマ数字", "로마 숫자", "Chiffres romains", "Римские цифры"),
    e!("短刻度", "Short ticks", "短い目盛り", "짧은 눈금", "Petites graduations", "Короткие деления"),
    e!("无刻度", "No ticks", "目盛りなし", "눈금 없음", "Sans graduations", "Без делений"),
    e!("素面", "Plain", "プレーン", "기본", "Simple", "Простой"),
    e!("粗体", "Bold", "太字", "굵게", "Gras", "Жирный"),
    e!("描边", "Outline", "縁取り", "외곽선", "Contour", "Обводка"),
    e!("发光", "Glow", "発光", "발광", "Lueur", "Свечение"),
    e!("胶囊", "Capsule", "カプセル", "캡슐", "Capsule", "Капсула"),
    e!(
        "自动（序列帧优先）",
        "Auto (frames first)",
        "自動（連番優先）",
        "자동 (프레임 우선)",
        "Auto (images d'abord)",
        "Авто (сначала кадры)"
    ),
    e!("单图动效", "Single image", "単一画像", "단일 이미지", "Image unique", "Одна картинка"),
    e!(
        "自动（弹托盘气泡）",
        "Auto (tray balloon)",
        "自動（トレイ通知）",
        "자동 (트레이 풍선)",
        "Auto (bulle de notification)",
        "Авто (уведомление в трее)"
    ),
    e!(
        "总是弹气泡（调试）",
        "Always balloon (debug)",
        "常に通知（デバッグ）",
        "항상 풍선 (디버그)",
        "Toujours (débogage)",
        "Всегда (отладка)"
    ),
    e!("不弹气泡", "No balloon", "通知なし", "풍선 없음", "Sans bulle", "Без уведомлений"),
    // ── 地区/方位 ───────────────────────────────────────────────────────
    e!("左上", "Top left", "左上", "왼쪽 위", "Haut gauche", "Слева сверху"),
    e!("顶部", "Top", "上", "위", "Haut", "Сверху"),
    e!("右上", "Top right", "右上", "오른쪽 위", "Haut droite", "Справа сверху"),
    e!("居左", "Left", "左", "왼쪽", "Gauche", "Слева"),
    e!("居中", "Center", "中央", "가운데", "Centre", "По центру"),
    e!("居右", "Right", "右", "오른쪽", "Droite", "Справа"),
    e!("左下", "Bottom left", "左下", "왼쪽 아래", "Bas gauche", "Слева снизу"),
    e!("底部", "Bottom", "下", "아래", "Bas", "Снизу"),
    e!("右下", "Bottom right", "右下", "오른쪽 아래", "Bas droite", "Справа снизу"),
    // ── 文件大类 ────────────────────────────────────────────────────────
    e!("文档", "Documents", "文書", "문서", "Documents", "Документы"),
    e!("表格", "Spreadsheets", "表計算", "스프레드시트", "Tableurs", "Таблицы"),
    e!("演示", "Presentations", "プレゼン", "프레젠테이션", "Présentations", "Презентации"),
    e!("图片", "Image", "画像", "이미지", "Image", "Изображение"),
    e!("音视频", "Audio/Video", "音声・動画", "오디오/비디오", "Audio/Vidéo", "Аудио/Видео"),
    e!("压缩包", "Archive", "圧縮ファイル", "압축 파일", "Archive", "Архив"),
    e!("网页", "Web pages", "Web ページ", "웹 페이지", "Pages web", "Веб-страницы"),
    e!("程序", "Programs", "プログラム", "프로그램", "Programmes", "Программы"),
    e!("其他", "Other", "その他", "기타", "Autres", "Прочее"),
    // ── 主界面：菜单与弹窗 ──────────────────────────────────────────────
    e!("自动整理", "Auto-sort now", "自動整理", "자동 정리", "Classer maintenant", "Упорядочить"),
    e!("恢复自动排列", "Restore auto-arrange", "自動整列に戻す", "자동 정렬 복원", "Rétablir l'alignement auto", "Вернуть авторазмещение"),
    e!("启用棋盘摆放（拖到空格）", "Enable free placement (drag to empty cell)", "自由配置を有効化（空きセルへドラッグ）", "자유 배치 사용 (빈 칸으로 끌기)", "Activer le placement libre (vers une case vide)", "Свободное размещение (в пустую ячейку)"),
    e!("新建盒子", "New box", "新規ボックス", "새 박스", "Nouvelle boîte", "Новый блок"),
    e!("新建待办盒", "New ToDo box", "ToDo ボックスを追加", "새 할 일 박스", "Nouvelle boîte ToDo", "Новый блок задач"),
    e!("粘贴文件到桌面", "Paste files to desktop", "ファイルをデスクトップに貼り付け", "데스크톱에 파일 붙여넣기", "Coller les fichiers sur le bureau", "Вставить файлы на рабочий стол"),
    e!("刷新内容", "Refresh", "更新", "새로 고침", "Actualiser", "Обновить"),
    e!("撤销上一步移动  Ctrl+Z", "Undo last move  Ctrl+Z", "直前の移動を元に戻す  Ctrl+Z", "마지막 이동 실행 취소  Ctrl+Z", "Annuler le dernier déplacement  Ctrl+Z", "Отменить последнее перемещение  Ctrl+Z"),
    e!("隐藏整理层", "Hide desktop layer", "整理レイヤーを隠す", "정리 레이어 숨기기", "Masquer la couche", "Скрыть слой"),
    e!("已选中 {} 项", "{} selected", "{} 件選択中", "{}개 선택됨", "{} sélectionnés", "Выбрано: {}"),
    e!("复制路径（{} 项）", "Copy paths ({} items)", "パスをコピー（{} 件）", "경로 복사 ({}개)", "Copier les chemins ({} éléments)", "Копировать пути ({} шт.)"),
    e!("移出盒子（{} 项）", "Remove from box ({} items)", "ボックスから出す（{} 件）", "박스에서 빼기 ({}개)", "Retirer de la boîte ({} éléments)", "Убрать из блока ({} шт.)"),
    e!("在盒子内移动", "Move within box", "ボックス内で移動", "박스 안에서 이동", "Déplacer dans la boîte", "Переместить внутри блока"),
    e!("加入盒子", "Add to box", "ボックスに追加", "박스에 추가", "Ajouter à une boîte", "Добавить в блок"),
    e!("没有可用的文件盒子", "No available file box", "利用できるファイルボックスがありません", "사용 가능한 파일 박스가 없습니다", "Aucune boîte de fichiers disponible", "Нет доступного блока файлов"),
    e!("添加到剪贴板盒", "Add to clipboard box", "クリップボードボックスに追加", "클립보드 박스에 추가", "Ajouter à la boîte presse-papiers", "Добавить в блок буфера"),
    e!("打开「回收站」", "Open Recycle Bin", "「ごみ箱」を開く", "'휴지통' 열기", "Ouvrir la Corbeille", "Открыть «Корзину»"),
    e!("打开「此电脑」", "Open This PC", "「PC」を開く", "'내 PC' 열기", "Ouvrir Ce PC", "Открыть «Этот компьютер»"),
    e!("复制 Shell 路径", "Copy shell path", "シェルパスをコピー", "셸 경로 복사", "Copier le chemin shell", "Копировать shell-путь"),
    e!("打开", "Open", "開く", "열기", "Ouvrir", "Открыть"),
    e!("在资源管理器中定位", "Show in File Explorer", "エクスプローラーで表示", "탐색기에서 위치 열기", "Afficher dans l'Explorateur", "Показать в Проводнике"),
    e!("重命名", "Rename", "名前を変更", "이름 바꾸기", "Renommer", "Переименовать"),
    e!("复制路径", "Copy path", "パスをコピー", "경로 복사", "Copier le chemin", "Копировать путь"),
    e!("移出盒子（放回桌面）", "Remove from box (back to desktop)", "ボックスから出す（デスクトップへ）", "박스에서 빼기 (데스크톱으로)", "Retirer de la boîte (vers le bureau)", "Убрать из блока (на рабочий стол)"),
    e!("配色与透明度", "Color & opacity", "配色と透明度", "색상 및 투명도", "Couleur et opacité", "Цвет и прозрачность"),
    e!("内容视图", "Content view", "表示形式", "콘텐츠 보기", "Affichage", "Вид содержимого"),
    e!("折叠", "Collapse", "折りたたむ", "접기", "Replier", "Свернуть"),
    e!("展开", "Expand", "展開", "펼치기", "Déplier", "Развернуть"),
    e!("锁定位置", "Lock position", "位置をロック", "위치 잠금", "Verrouiller la position", "Закрепить положение"),
    e!("解锁位置", "Unlock position", "位置ロックを解除", "위치 잠금 해제", "Déverrouiller la position", "Открепить положение"),
    e!("排序方式", "Sort by", "並べ替え", "정렬 기준", "Trier par", "Сортировка"),
    e!("新建到桌面", "Create on desktop", "デスクトップに作成", "데스크톱에 만들기", "Créer sur le bureau", "Создать на рабочем столе"),
    e!("文件夹", "Folder", "フォルダー", "폴더", "Dossier", "Папка"),
    e!("文本文档", "Text document", "テキスト文書", "텍스트 문서", "Document texte", "Текстовый документ"),
    e!("粘贴文件到盒子", "Paste files into box", "ファイルをボックスに貼り付け", "박스에 파일 붙여넣기", "Coller des fichiers dans la boîte", "Вставить файлы в блок"),
    e!("清理失效引用（{}）", "Clean invalid refs ({})", "無効な参照を整理（{}）", "유효하지 않은 참조 정리 ({})", "Nettoyer les références invalides ({})", "Очистить недействительные ссылки ({})"),
    e!("关闭盒子（隐藏，可重开）", "Close box (hidden, can reopen)", "ボックスを閉じる（非表示・再表示可）", "박스 닫기 (숨김, 다시 열기 가능)", "Fermer la boîte (masquée, réouvrable)", "Закрыть блок (скрыть, можно вернуть)"),
    e!("删除待办盒子（清空全部事项）", "Delete ToDo box (clears all items)", "ToDo ボックスを削除（全項目を消去）", "할 일 박스 삭제 (모든 항목 비움)", "Supprimer la boîte ToDo (efface tout)", "Удалить блок задач (все пункты)"),
    e!("解散盒子（不删除文件）", "Dissolve box (keeps files)", "ボックスを解散（ファイルは残す）", "박스 해체 (파일 유지)", "Dissoudre la boîte (fichiers conservés)", "Расформировать блок (файлы остаются)"),
    e!("删除盒子及文件（暂不启用）", "Delete box and files (disabled)", "ボックスとファイルを削除（未実装）", "박스와 파일 삭제 (비활성)", "Supprimer la boîte et les fichiers (désactivé)", "Удалить блок и файлы (недоступно)"),
    e!("盒子配色", "Box color", "ボックスの配色", "박스 색상", "Couleur de la boîte", "Цвет блока"),
    e!("底色", "Background", "背景色", "배경색", "Fond", "Фон"),
    e!("不透明度越低，弹窗与其上文字越需要更实的底板。", "Lower opacity makes dialogs and their text rely on a more solid backing.", "不透明度が低いほど、ポップアップと文字にはより実った下地が必要です。", "불투명도가 낮을수록 팝업과 글자에 더 진한 바탕이 필요합니다.", "Plus l'opacité est faible, plus le texte a besoin d'un fond plus opaque.", "Чем ниже непрозрачность, тем плотнее нужна подложка для текста."),
    e!("当前：约 {}% 不透明", "Current: about {}% opaque", "現在：約 {}% 不透明", "현재: 약 {}% 불투명", "Actuel : environ {} % opaque", "Сейчас: около {}% непрозрачности"),
    e!("应用更改", "Apply", "適用", "적용", "Appliquer", "Применить"),
    e!("取消", "Cancel", "キャンセル", "취소", "Annuler", "Отмена"),
    e!("确认删除", "Delete", "削除する", "삭제", "Supprimer", "Удалить"),
    e!("确认解散", "Dissolve", "解散する", "해체", "Dissoudre", "Расформировать"),
    e!("确认后立即生效，且无法恢复。", "Takes effect immediately and cannot be undone.", "実行後はすぐ反映され、元に戻せません。", "확인 즉시 적용되며 되돌릴 수 없습니다.", "Effet immédiat et irréversible.", "Действует сразу и необратимо."),
    e!("不会影响磁盘上的任何文件。", "No files on disk are affected.", "ディスク上のファイルには影響しません。", "디스크의 파일에는 영향이 없습니다.", "Aucun fichier sur le disque n'est affecté.", "Файлы на диске не затрагиваются."),
    e!("删除待办盒子", "Delete ToDo box", "ToDo ボックスを削除", "할 일 박스 삭제", "Supprimer la boîte ToDo", "Удалить блок задач"),
    e!("解散盒子", "Dissolve box", "ボックスを解散", "박스 해체", "Dissoudre la boîte", "Расформировать блок"),
    e!("将删除「{}」并清空其中 {} 条事项，此操作不可撤销。\n关闭只是隐藏、可在设置页重开；删除不会保留任何内容。", "This deletes \"{}\" and its {} items permanently. Closing only hides it and it can be reopened in Settings; deleting keeps nothing.", "「{}」を削除し、中にある {} 件の項目も消去します。元に戻せません。\n閉じるだけなら非表示になり、設定ページから再表示できます。削除すると何も残りません。", "\"{}\"와 그 안의 {}개 항목을 삭제하며 되돌릴 수 없습니다.\n닫기는 숨김만 하고 설정에서 다시 열 수 있습니다. 삭제는 아무것도 남기지 않습니다.", "Cela supprime « {} » et ses {} éléments, sans retour possible.\nFermer masque seulement et peut être rouvert dans les réglages ; supprimer ne conserve rien.", "Удаляет «{}» и {} пунктов без возможности отмены.\nЗакрытие только скрывает блок (можно вернуть в настройках); удаление ничего не сохраняет."),
    e!("将解散「{}」并删除 {} 条成员引用。\n不会删除任何真实文件，这些图标会立即回到桌面。", "This dissolves \"{}\" and removes {} member references.\nNo real files are deleted; the icons return to the desktop immediately.", "「{}」を解散し、{} 件のメンバー参照を削除します。\n実際のファイルは削除されず、アイコンはすぐデスクトップに戻ります。", "\"{}\"를 해체하고 {}개의 구성원 참조를 삭제합니다.\n실제 파일은 삭제되지 않으며 아이콘은 즉시 데스크톱으로 돌아갑니다.", "Cela dissout « {} » et retire {} références.\nAucun fichier réel n'est supprimé ; les icônes reviennent au bureau.", "Расформировывает «{}» и удаляет {} ссылок.\nРеальные файлы не удаляются, значки сразу возвращаются на рабочий стол."),
    e!("快捷设置（相对当前时间）", "Quick presets (relative to now)", "クイック設定（現在時刻基準）", "빠른 설정 (현재 시각 기준)", "Préréglages (par rapport à maintenant)", "Быстрые варианты (от текущего времени)"),
    e!("手动输入", "Manual input", "手動入力", "직접 입력", "Saisie manuelle", "Ввод вручную"),
    e!("如 11-20 14:30、明天 09:00、下周一 9点", "e.g. 11-20 14:30, tomorrow 09:00, next Monday 9:00", "例：11-20 14:30、明日 09:00、来週月曜 9時", "예: 11-20 14:30, 내일 09:00, 다음 주 월요일 9시", "ex. : 11-20 14:30, demain 09:00, lundi prochain 9 h", "напр. 11-20 14:30, завтра 09:00, в следующий понедельник 9:00"),
    e!("或分开填写", "Or fill in separately", "または個別に入力", "또는 따로 입력", "Ou remplir séparément", "Или заполнить отдельно"),
    e!("只设日期", "Date only", "日付のみ", "날짜만", "Date seulement", "Только дата"),
    e!("重复", "Repeat", "繰り返し", "반복", "Répéter", "Повтор"),
    e!("每 {} 小时", "Every {} h", "{} 時間ごと", "{}시간마다", "Toutes les {} h", "Каждые {} ч"),
    e!("每 {} 分钟", "Every {} min", "{} 分ごと", "{}분마다", "Toutes les {} min", "Каждые {} мин"),
    e!("手输支持 2026-11-20 14:30 / 11-20 14:30 / 明天 09:00 / 下周一 9点 / 14:30；只写日期时按每日提醒时刻提醒。", "Accepts 2026-11-20 14:30 / 11-20 14:30 / tomorrow 09:00 / next Monday 9:00 / 14:30; a bare date uses the daily reminder time.", "2026-11-20 14:30 / 11-20 14:30 / 明日 09:00 / 来週月曜 9時 / 14:30 に対応。日付のみの場合は毎日のリマインド時刻に通知します。", "2026-11-20 14:30 / 11-20 14:30 / 내일 09:00 / 다음 주 월요일 9시 / 14:30 지원. 날짜만 쓰면 매일 알림 시각에 알립니다.", "Accepte 2026-11-20 14:30 / 11-20 14:30 / demain 09:00 / lundi prochain 9 h / 14:30 ; une date seule utilise l'heure quotidienne.", "Поддерживается 2026-11-20 14:30 / 11-20 14:30 / завтра 09:00 / следующий понедельник 9:00 / 14:30; только дата — в ежедневное время."),
    e!("保存", "Save", "保存", "저장", "Enregistrer", "Сохранить"),
    e!("30 分钟后", "In 30 min", "30 分後", "30분 후", "Dans 30 min", "Через 30 мин"),
    e!("1 小时后", "In 1 hour", "1 時間後", "1시간 후", "Dans 1 heure", "Через 1 час"),
    e!("3 小时后", "In 3 hours", "3 時間後", "3시간 후", "Dans 3 heures", "Через 3 часа"),
    e!("今天 18:00", "Today 18:00", "今日 18:00", "오늘 18:00", "Aujourd'hui 18:00", "Сегодня 18:00"),
    e!("明天 09:00", "Tomorrow 09:00", "明日 09:00", "내일 09:00", "Demain 09:00", "Завтра 09:00"),
    e!("下周一 09:00", "Next Monday 09:00", "来週月曜 09:00", "다음 주 월요일 09:00", "Lundi prochain 09:00", "Следующий понедельник 09:00"),
    // ── 剪贴板 / 待办盒内文案 ───────────────────────────────────────────
    e!("全部", "All", "すべて", "전체", "Tout", "Все"),
    e!("文本", "Text", "テキスト", "텍스트", "Texte", "Текст"),
    e!("文件", "Files", "ファイル", "파일", "Fichiers", "Файлы"),
    e!("搜索内容或来源", "Search content or source", "内容やコピー元を検索", "내용 또는 출처 검색", "Rechercher le contenu ou la source", "Поиск по содержимому или источнику"),
    e!("清空", "Clear", "クリア", "비우기", "Effacer", "Очистить"),
    e!("没有匹配的记录", "No matching entries", "一致する記録がありません", "일치하는 기록이 없습니다", "Aucune entrée correspondante", "Нет подходящих записей"),
    e!("粘贴到前台窗口", "Paste to active window", "前面ウィンドウに貼り付け", "활성 창에 붙여넣기", "Coller dans la fenêtre active", "Вставить в активное окно"),
    e!("取消置顶", "Unpin", "ピン留めを解除", "고정 해제", "Désépingler", "Открепить"),
    e!("置顶", "Pin", "ピン留め", "고정", "Épingler", "Закрепить"),
    e!("复制文本", "Copy text", "テキストをコピー", "텍스트 복사", "Copier le texte", "Копировать текст"),
    e!("添加", "Add", "追加", "추가", "Ajouter", "Добавить"),
    e!("+ 添加待办，回车确认", "+ Add a ToDo, press Enter", "＋ ToDo を追加、Enter で確定", "+ 할 일 추가, Enter로 확인", "+ Ajouter un ToDo, Entrée pour valider", "+ Добавить задачу, Enter — подтвердить"),
    e!("还没有待办，在上方输入框添加", "No ToDos yet. Add one above.", "ToDo はまだありません。上の入力欄から追加してください。", "아직 할 일이 없습니다. 위 입력란에서 추가하세요.", "Aucun ToDo. Ajoutez-en un ci-dessus.", "Задач пока нет. Добавьте выше."),
    e!("编辑", "Edit", "編集", "편집", "Modifier", "Изменить"),
    e!("标记完成", "Mark done", "完了にする", "완료 표시", "Marquer terminé", "Отметить выполненным"),
    e!("标记未完成", "Mark not done", "未完了にする", "미완료 표시", "Marquer non terminé", "Отметить невыполненным"),
    e!("置顶（手动排序）", "Move to top (manual sort)", "先頭へ（手動並べ替え）", "맨 위로 (수동 정렬)", "Mettre en haut (tri manuel)", "Наверх (ручная сортировка)"),
    e!("设置到期时间…", "Set due time…", "期限を設定…", "기한 설정…", "Définir l'échéance…", "Задать срок…"),
    e!("稍后提醒 {} 分钟", "Snooze {} min", "{} 分後にもう一度通知", "{}분 후 다시 알림", "Rappel dans {} min", "Напомнить через {} мин"),
    e!("清除到期时间", "Clear due time", "期限を解除", "기한 지우기", "Effacer l'échéance", "Убрать срок"),
    e!("添加待办…", "Add a ToDo…", "ToDo を追加…", "할 일 추가…", "Ajouter un ToDo…", "Добавить задачу…"),
    e!("右键桌面可新建盒子 · 把桌面图标拖进盒子即可收纳（文件保持原位）", "Right-click the desktop to create a box · drag icons in to store them (files stay put)", "デスクトップを右クリックしてボックスを作成 · アイコンをドラッグして収納（ファイルは元の場所のまま）", "데스크톱을 우클릭해 박스 생성 · 아이콘을 끌어 담기 (파일은 원래 위치 유지)", "Clic droit sur le bureau pour créer une boîte · glissez-y des icônes (les fichiers restent en place)", "Правый клик по рабочему столу — создать блок · перетащите значки (файлы остаются на месте)"),
    // ── 主界面：操作提示 ────────────────────────────────────────────────
    e!("已设置到期时间", "Due time set", "期限を設定しました", "기한을 설정했습니다", "Échéance définie", "Срок установлен"),
    e!("已清除到期时间", "Due time cleared", "期限を解除しました", "기한을 지웠습니다", "Échéance effacée", "Срок удалён"),
    e!("{} 分钟内不再提醒", "No reminders for {} min", "{} 分間は通知しません", "{}분 동안 알리지 않음", "Aucun rappel pendant {} min", "Не напоминать {} мин"),
    e!("当前窗口无法获得键盘焦点，编辑未开始", "The window can't take keyboard focus; editing did not start", "ウィンドウがキーボードフォーカスを取得できず、編集を開始できませんでした", "창이 키보드 포커스를 얻지 못해 편집을 시작하지 못했습니다", "La fenêtre n'obtient pas le focus clavier ; édition non démarrée", "Окно не получило фокус клавиатуры, редактирование не начато"),
    e!("已移动 {} · Ctrl+Z 可撤销", "Moved {} · Ctrl+Z to undo", "{} を移動しました · Ctrl+Z で元に戻す", "{} 이동됨 · Ctrl+Z로 실행 취소", "{} déplacé · Ctrl+Z pour annuler", "Перемещено {} · Ctrl+Z — отменить"),
    e!("文件操作失败：{}", "File operation failed: {}", "ファイル操作に失敗：{}", "파일 작업 실패: {}", "Échec de l'opération : {}", "Ошибка операции с файлом: {}"),
    e!("已撤销上一步", "Last step undone", "直前の操作を元に戻しました", "마지막 단계를 취소했습니다", "Dernière étape annulée", "Последнее действие отменено"),
    e!("删除失败：{}", "Delete failed: {}", "削除に失敗：{}", "삭제 실패: {}", "Échec de la suppression : {}", "Не удалось удалить: {}"),
    e!("已重新加载桌面与盒子内容", "Desktop and boxes reloaded", "デスクトップとボックスの内容を再読み込みしました", "데스크톱과 박스 내용을 다시 불러왔습니다", "Bureau et boîtes rechargés", "Рабочий стол и блоки перезагружены"),
    e!("热键更新失败（消息窗口未就绪）", "Hotkey update failed (message window not ready)", "ホットキー更新に失敗（メッセージウィンドウ未準備）", "단축키 갱신 실패 (메시지 창 준비 안 됨)", "Échec de mise à jour du raccourci (fenêtre non prête)", "Не удалось обновить клавишу (окно не готово)"),
    e!("热键格式无效，已保留原热键", "Invalid hotkey; the original is kept", "ホットキーの形式が無効なため、元のキーを保持します", "단축키 형식이 잘못되어 기존 단축키를 유지합니다", "Raccourci invalide ; l'ancien est conservé", "Неверный формат; прежняя клавиша сохранена"),
    e!("启动台热键更新失败（消息窗口未就绪）", "Launcher hotkey update failed (message window not ready)", "ランチャーのホットキー更新に失敗（メッセージウィンドウ未準備）", "런처 단축키 갱신 실패 (메시지 창 준비 안 됨)", "Échec du raccourci du lanceur (fenêtre non prête)", "Не удалось обновить клавишу лаунчера (окно не готово)"),
    e!("启动台热键格式无效，已保留原热键", "Invalid launcher hotkey; the original is kept", "ランチャーのホットキー形式が無効なため、元のキーを保持します", "런처 단축키 형식이 잘못되어 기존 단축키를 유지합니다", "Raccourci du lanceur invalide ; l'ancien est conservé", "Неверный формат клавиши лаунчера; прежняя сохранена"),
    e!("已占位图标位置不变；恢复自动排列后按新排序", "Placed icons stay put; restoring auto-arrange applies the new order", "配置済みアイコンの位置は変わりません。自動整列に戻すと新しい順序で並びます", "배치된 아이콘 위치는 그대로이며, 자동 정렬 복원 시 새 순서가 적용됩니다", "Les icônes placées ne bougent pas ; l'alignement auto appliquera le nouvel ordre", "Размещённые значки не двигаются; авторазмещение применит новый порядок"),
    e!("设置开机自启失败：{}", "Failed to enable autostart: {}", "自動起動の設定に失敗：{}", "자동 시작 설정 실패: {}", "Échec de l'activation du démarrage auto : {}", "Не удалось включить автозапуск: {}"),
    e!("已整理 {} 项（文件保持原位未被移动）", "Sorted {} items (files were not moved)", "{} 件を整理しました（ファイルは移動していません）", "{}개를 정리했습니다 (파일은 이동되지 않음)", "{} éléments classés (aucun fichier déplacé)", "Упорядочено {} (файлы не перемещались)"),
    e!("没有可收纳的图标（可能已被手动覆盖排除）", "No icons to store (possibly excluded manually)", "収納できるアイコンがありません（手動で除外された可能性）", "담을 아이콘이 없습니다 (수동으로 제외되었을 수 있음)", "Aucune icône à ranger (peut-être exclue manuellement)", "Нечего размещать (возможно, исключено вручную)"),
    e!("桌面上没有可整理的图标", "No icons on the desktop to sort", "デスクトップに整理できるアイコンがありません", "데스크톱에 정리할 아이콘이 없습니다", "Aucune icône à classer sur le bureau", "На рабочем столе нет значков для сортировки"),
    e!("剪贴板盒已显示", "Clipboard box shown", "クリップボードボックスを表示しました", "클립보드 박스를 표시했습니다", "Boîte presse-papiers affichée", "Блок буфера обмена показан"),
    e!("剪贴板盒已存在", "Clipboard box already exists", "クリップボードボックスは既にあります", "클립보드 박스가 이미 있습니다", "La boîte presse-papiers existe déjà", "Блок буфера уже существует"),
    e!("已新建待办盒，点击顶部输入框添加待办", "ToDo box created; add items in the input at the top", "ToDo ボックスを作成しました。上部の入力欄から追加してください", "할 일 박스를 만들었습니다. 상단 입력란에서 추가하세요", "Boîte ToDo créée ; ajoutez des éléments en haut", "Блок задач создан; добавляйте задачи в поле сверху"),
    e!("无法启动后台移动：{}", "Could not start background move: {}", "バックグラウンド移動を開始できません：{}", "백그라운드 이동을 시작할 수 없습니다: {}", "Impossible de lancer le déplacement : {}", "Не удалось запустить фоновое перемещение: {}"),
    e!("还有文件操作未完成，请稍后再撤销", "File operations are still running; undo later", "ファイル操作が進行中です。しばらくしてから元に戻してください", "파일 작업이 진행 중입니다. 잠시 후 실행 취소하세요", "Des opérations sont en cours ; annulez plus tard", "Операции ещё выполняются; отмените позже"),
    e!("没有可撤销的操作", "Nothing to undo", "元に戻せる操作がありません", "실행 취소할 작업이 없습니다", "Rien à annuler", "Нечего отменять"),
    e!("无法启动后台撤销：{}", "Could not start background undo: {}", "バックグラウンドの取り消しを開始できません：{}", "백그라운드 실행 취소를 시작할 수 없습니다: {}", "Impossible de lancer l'annulation : {}", "Не удалось запустить отмену: {}"),
    e!("剪贴板里没有文件列表", "The clipboard has no file list", "クリップボードにファイル一覧がありません", "클립보드에 파일 목록이 없습니다", "Le presse-papiers ne contient pas de liste de fichiers", "В буфере нет списка файлов"),
    e!("剪贴板里没有文件", "The clipboard has no files", "クリップボードにファイルがありません", "클립보드에 파일이 없습니다", "Le presse-papiers ne contient pas de fichiers", "В буфере нет файлов"),
    e!("已向盒子添加 {} 个引用（文件保持原位）", "Added {} references to the box (files stay put)", "ボックスに {} 件の参照を追加しました（ファイルは元のまま）", "박스에 {}개 참조를 추가했습니다 (파일은 원래 위치 유지)", "{} références ajoutées à la boîte (fichiers en place)", "В блок добавлено {} ссылок (файлы на месте)"),
    e!("已复制名称选中文本（{} 字）", "Copied the selected name text ({} chars)", "選択した名前のテキストをコピーしました（{} 文字）", "선택한 이름 텍스트를 복사했습니다 ({}자)", "Texte du nom sélectionné copié ({} car.)", "Скопирован выделенный текст имени ({} симв.)"),
    e!("写入剪贴板失败", "Failed to write to the clipboard", "クリップボードへの書き込みに失敗しました", "클립보드에 쓰지 못했습니다", "Échec de l'écriture dans le presse-papiers", "Не удалось записать в буфер обмена"),
    e!("已复制文件路径", "File path copied", "ファイルパスをコピーしました", "파일 경로를 복사했습니다", "Chemin du fichier copié", "Путь к файлу скопирован"),
    e!("已加入剪贴板盒", "Added to the clipboard box", "クリップボードボックスに追加しました", "클립보드 박스에 추가했습니다", "Ajouté à la boîte presse-papiers", "Добавлено в блок буфера"),
    e!("已加入目标盒子（文件保持原位）", "Added to the target box (files stay put)", "目的のボックスに追加しました（ファイルは元のまま）", "대상 박스에 추가했습니다 (파일은 원래 위치 유지)", "Ajouté à la boîte cible (fichiers en place)", "Добавлено в целевой блок (файлы на месте)"),
    e!("该文件已在目标盒子中", "The file is already in the target box", "そのファイルは既に目的のボックスにあります", "해당 파일은 이미 대상 박스에 있습니다", "Le fichier est déjà dans la boîte cible", "Файл уже в целевом блоке"),
    e!("已移出盒子（文件仍在原位置）", "Removed from the box (the file stays put)", "ボックスから出しました（ファイルは元の位置のまま）", "박스에서 뺐습니다 (파일은 원래 위치 유지)", "Retiré de la boîte (le fichier reste en place)", "Убрано из блока (файл на месте)"),
    e!("剪切", "Cut", "切り取り", "잘라내기", "Couper", "Вырезать"),
    e!("系统{}已执行，文件消失后将自动清理盒子引用", "System {} performed; box references clean up when the file disappears", "システムの{}を実行しました。ファイルが消えるとボックスの参照を自動整理します", "시스템 {}을(를) 실행했습니다. 파일이 사라지면 박스 참조를 자동 정리합니다", "{} système effectué ; les références seront nettoyées si le fichier disparaît", "Системное действие «{}» выполнено; ссылки очистятся при исчезновении файла"),
    e!("定位失败：{}", "Could not locate: {}", "場所を開けません：{}", "위치를 열 수 없습니다: {}", "Impossible de localiser : {}", "Не удалось открыть расположение: {}"),
    e!("「{}」是系统项，不能重命名", "\"{}\" is a system item and cannot be renamed", "「{}」はシステム項目のため名前を変更できません", "\"{}\"는 시스템 항목이라 이름을 바꿀 수 없습니다", "« {} » est un élément système et ne peut pas être renommé", "«{}» — системный элемент, переименование недоступно"),
    e!("已取消重命名", "Rename cancelled", "名前の変更をキャンセルしました", "이름 바꾸기를 취소했습니다", "Renommage annulé", "Переименование отменено"),
    e!("重命名失败：{}", "Rename failed: {}", "名前の変更に失敗：{}", "이름 바꾸기 실패: {}", "Échec du renommage : {}", "Не удалось переименовать: {}"),
    e!("已重命名为「{}」（存在同名盒子）", "Renamed to \"{}\" (a box with the same name exists)", "「{}」に変更しました（同名のボックスがあります）", "\"{}\"(으)로 변경했습니다 (같은 이름의 박스가 있음)", "Renommé en « {} » (une boîte du même nom existe)", "Переименовано в «{}» (есть блок с таким именем)"),
    e!("已重命名为「{}」", "Renamed to \"{}\"", "「{}」に変更しました", "\"{}\"(으)로 변경했습니다", "Renommé en « {} »", "Переименовано в «{}»"),
    e!("重命名失败：无法确定所在目录", "Rename failed: cannot determine the folder", "名前の変更に失敗：フォルダーを特定できません", "이름 바꾸기 실패: 폴더를 확인할 수 없습니다", "Échec du renommage : dossier introuvable", "Не удалось переименовать: папка не определена"),
    e!("已新建盒子，把桌面图标拖进来即可收纳（文件保持原位）", "Box created; drag desktop icons in to store them (files stay put)", "ボックスを作成しました。デスクトップのアイコンをドラッグして収納できます（ファイルは元のまま）", "박스를 만들었습니다. 데스크톱 아이콘을 끌어 담으세요 (파일은 원래 위치 유지)", "Boîte créée ; glissez-y des icônes (fichiers en place)", "Блок создан; перетащите значки (файлы на месте)"),
    e!("盒子已解散（未删除任何文件，桌面已重新显示这些图标）", "Box dissolved (no files deleted; icons are back on the desktop)", "ボックスを解散しました（ファイルは削除されず、アイコンはデスクトップに戻りました）", "박스를 해체했습니다 (파일 삭제 없음, 아이콘은 데스크톱으로 돌아감)", "Boîte dissoute (aucun fichier supprimé ; icônes de retour)", "Блок расформирован (файлы не удалены, значки на рабочем столе)"),
    e!("待办盒子已删除，清空 {} 条事项", "ToDo box deleted; {} items cleared", "ToDo ボックスを削除し、{} 件の項目を消去しました", "할 일 박스를 삭제하고 {}개 항목을 비웠습니다", "Boîte ToDo supprimée ; {} éléments effacés", "Блок задач удалён; очищено {} пунктов"),
    e!("打开失败：{}", "Failed to open: {}", "開けませんでした：{}", "열기 실패: {}", "Échec de l'ouverture : {}", "Не удалось открыть: {}"),
    e!("盒子已关闭（内容与几何保留，可在设置页重新打开）", "Box closed (content and geometry kept; reopen in Settings)", "ボックスを閉じました（内容と位置は保持され、設定ページから再表示できます）", "박스를 닫았습니다 (내용과 위치 유지, 설정에서 다시 열 수 있음)", "Boîte fermée (contenu et géométrie conservés ; réouverture dans les réglages)", "Блок закрыт (содержимое и геометрия сохранены; вернуть можно в настройках)"),
    e!("盒子已重新打开", "Box reopened", "ボックスを再表示しました", "박스를 다시 열었습니다", "Boîte rouverte", "Блок снова открыт"),
    e!("剪贴板历史已清空", "Clipboard history cleared", "クリップボード履歴を消去しました", "클립보드 기록을 비웠습니다", "Historique du presse-papiers effacé", "История буфера очищена"),
    e!("新建文件夹失败：{}", "Failed to create folder: {}", "フォルダーの作成に失敗：{}", "폴더 만들기 실패: {}", "Échec de la création du dossier : {}", "Не удалось создать папку: {}"),
    e!("新建文本文档失败：{}", "Failed to create text document: {}", "テキスト文書の作成に失敗：{}", "텍스트 문서 만들기 실패: {}", "Échec de la création du document : {}", "Не удалось создать документ: {}"),
    e!("已清理 {} 条失效引用", "Cleaned {} invalid references", "無効な参照を {} 件整理しました", "유효하지 않은 참조 {}개를 정리했습니다", "{} références invalides nettoyées", "Очищено {} недействительных ссылок"),
    e!("拖到已占格：{}", "Dropping on occupied cell: {}", "使用中のセルへのドロップ：{}", "사용 중인 칸에 놓기: {}", "Dépôt sur une case occupée : {}", "Сброс на занятую ячейку: {}"),
    e!("多选状态下不支持行内重命名", "Inline rename is unavailable with multiple items selected", "複数選択中は行内の名前変更に対応していません", "여러 항목을 선택한 상태에서는 인라인 이름 바꾸기를 지원하지 않습니다", "Le renommage en ligne n'est pas disponible en sélection multiple", "Переименование в строке недоступно при множественном выборе"),
    e!("{} 个系统项不能删除，已跳过", "{} system items cannot be deleted and were skipped", "システム項目 {} 件は削除できないためスキップしました", "시스템 항목 {}개는 삭제할 수 없어 건너뛰었습니다", "{} éléments système non supprimables ont été ignorés", "{} системных элементов нельзя удалить, пропущено"),
    e!("已加入 {} 项到目标盒子（文件保持原位）", "Added {} items to the target box (files stay put)", "目的のボックスに {} 件追加しました（ファイルは元のまま）", "대상 박스에 {}개를 추가했습니다 (파일은 원래 위치 유지)", "{} éléments ajoutés à la boîte cible (fichiers en place)", "В целевой блок добавлено {} (файлы на месте)"),
    e!("已复制 {} 条路径", "Copied {} paths", "{} 件のパスをコピーしました", "경로 {}개를 복사했습니다", "{} chemins copiés", "Скопировано путей: {}"),
    e!("已移出 {} 项（文件仍在原位置）", "Removed {} items (files stay put)", "{} 件を出しました（ファイルは元の位置のまま）", "{}개를 뺐습니다 (파일은 원래 위치 유지)", "{} éléments retirés (fichiers en place)", "Убрано {} (файлы на месте)"),
    e!("已移动 {} 项到目标盒子（文件保持原位）", "Moved {} items to the target box (files stay put)", "{} 件を目的のボックスへ移動しました（ファイルは元のまま）", "{}개를 대상 박스로 이동했습니다 (파일은 원래 위치 유지)", "{} éléments déplacés vers la boîte cible (fichiers en place)", "Перемещено {} в целевой блок (файлы на месте)"),
    e!("已加入 {} 条路径到剪贴板", "Added {} paths to the clipboard", "{} 件のパスをクリップボードに追加しました", "경로 {}개를 클립보드에 추가했습니다", "{} chemins ajoutés au presse-papiers", "В буфер добавлено путей: {}"),
    e!("已刷新桌面与盒子内容", "Desktop and boxes refreshed", "デスクトップとボックスの内容を更新しました", "데스크톱과 박스 내용을 새로 고쳤습니다", "Bureau et boîtes actualisés", "Рабочий стол и блоки обновлены"),
    e!("棋盘布局尚未就绪，整组移动已取消", "The grid isn't ready; group move cancelled", "グリッドの準備ができていないため、グループ移動を中止しました", "그리드가 준비되지 않아 그룹 이동을 취소했습니다", "La grille n'est pas prête ; déplacement de groupe annulé", "Сетка не готова; групповое перемещение отменено"),
    e!("未落在桌面格子上，整组移动已取消", "Not dropped on a desktop cell; group move cancelled", "デスクトップのセル上ではないため、グループ移動を中止しました", "데스크톱 칸에 놓이지 않아 그룹 이동을 취소했습니다", "Dépôt hors d'une case ; déplacement annulé", "Сброс не на ячейку; групповое перемещение отменено"),
    e!("跨屏整组移动暂不支持", "Group moves across screens aren't supported yet", "画面をまたぐグループ移動には未対応です", "화면 간 그룹 이동은 아직 지원되지 않습니다", "Le déplacement de groupe entre écrans n'est pas pris en charge", "Групповое перемещение между экранами не поддерживается"),
    e!("整组超出棋盘边界，已取消移动", "The group exceeds the grid bounds; move cancelled", "グループがグリッドの範囲を超えるため、移動を中止しました", "그룹이 그리드 범위를 벗어나 이동을 취소했습니다", "Le groupe dépasse la grille ; déplacement annulé", "Группа выходит за границы сетки; перемещение отменено"),
    e!("目标区域已被占用，整组未移动", "The target area is occupied; group not moved", "対象領域が使用中のため、グループは移動していません", "대상 영역이 사용 중이라 그룹을 이동하지 않았습니다", "La zone cible est occupée ; groupe non déplacé", "Целевая область занята; группа не перемещена"),
    e!("已整体移动 {} 项", "Moved {} items as a group", "{} 件をまとめて移動しました", "{}개를 한꺼번에 이동했습니다", "{} éléments déplacés ensemble", "Перемещено {} элементов"),
    e!("已清理 {} 条失效引用（{}）", "Cleaned {} invalid references ({})", "無効な参照を {} 件整理しました（{}）", "유효하지 않은 참조 {}개를 정리했습니다 ({})", "{} références invalides nettoyées ({})", "Очищено {} недействительных ссылок ({})"),
    e!("预览源已不存在，已取消选中", "The preview source no longer exists; selection cleared", "プレビュー元が存在しないため、選択を解除しました", "미리보기 원본이 없어 선택을 해제했습니다", "La source de l'aperçu n'existe plus ; sélection annulée", "Источник предпросмотра исчез; выбор снят"),
    e!("预览内容仍在读取，稍后再复制", "The preview is still loading; copy later", "プレビューを読み込み中です。後でもう一度コピーしてください", "미리보기를 아직 불러오는 중입니다. 잠시 후 복사하세요", "L'aperçu charge encore ; copiez plus tard", "Предпросмотр ещё загружается; скопируйте позже"),
    e!("当前预览没有可复制的文本", "This preview has no copyable text", "このプレビューにはコピーできるテキストがありません", "현재 미리보기에 복사할 텍스트가 없습니다", "Cet aperçu ne contient pas de texte copiable", "В предпросмотре нет текста для копирования"),
    e!("预览内容为空", "The preview is empty", "プレビューの内容が空です", "미리보기 내용이 비어 있습니다", "L'aperçu est vide", "Предпросмотр пуст"),
    e!("已复制预览全文（{} 字）", "Copied the full preview ({} chars)", "プレビュー全文をコピーしました（{} 文字）", "미리보기 전체를 복사했습니다 ({}자)", "Aperçu complet copié ({} car.)", "Скопирован весь предпросмотр ({} симв.)"),
    e!("已取消：拖到桌面空白处才能移出盒子", "Cancelled: drop on an empty desktop spot to remove from the box", "中止：ボックスから出すにはデスクトップの空き場所へドロップしてください", "취소됨: 박스에서 빼려면 데스크톱 빈 곳에 놓으세요", "Annulé : déposez sur une zone vide du bureau pour retirer", "Отменено: перетащите на пустое место рабочего стола"),
    e!("系统项不能从盒子里移出", "System items cannot be removed from the box", "システム項目はボックスから出せません", "시스템 항목은 박스에서 뺄 수 없습니다", "Les éléments système ne peuvent pas être retirés", "Системные элементы нельзя убрать из блока"),
    e!("桌面尚未就绪，已取消；请稍后再试", "The desktop isn't ready; cancelled. Try again shortly.", "デスクトップの準備ができていないため中止しました。しばらくしてからお試しください", "데스크톱이 준비되지 않아 취소했습니다. 잠시 후 다시 시도하세요", "Le bureau n'est pas prêt ; annulé. Réessayez plus tard.", "Рабочий стол не готов; отменено. Повторите позже."),
    e!("无法读取当前桌面布局，已取消", "Could not read the desktop layout; cancelled", "現在のデスクトップ配置を読み取れないため中止しました", "현재 데스크톱 배치를 읽을 수 없어 취소했습니다", "Impossible de lire la disposition du bureau ; annulé", "Не удалось прочитать раскладку рабочего стола; отменено"),
    e!("没有可移出的条目", "No items to remove", "移出できる項目がありません", "뺄 항목이 없습니다", "Aucun élément à retirer", "Нечего убирать"),
    e!("已移出盒子；当前没有可用桌面格子", "Removed from the box; no free desktop cell right now", "ボックスから出しました。現在、空きセルがありません", "박스에서 뺐습니다. 현재 빈 칸이 없습니다", "Retiré de la boîte ; aucune case libre actuellement", "Убрано из блока; свободных ячеек сейчас нет"),
    e!("已移动 {} 项到目标位置", "Moved {} items to the target", "{} 件を目的の位置へ移動しました", "{}개를 대상 위치로 이동했습니다", "{} éléments déplacés vers la cible", "Перемещено {} в цель"),
    e!("拖出失败：系统拖放未完成", "Drag-out failed: the system drag did not complete", "ドラッグアウトに失敗：システムのドラッグが完了しませんでした", "끌어내기 실패: 시스템 드래그가 완료되지 않았습니다", "Échec du glisser : le glisser système n'a pas abouti", "Не удалось перетащить: системное перетаскивание не завершилось"),
    e!("已加入盒子 {} 项（文件保持原位）", "Added {} items to the box (files stay put)", "ボックスに {} 件追加しました（ファイルは元のまま）", "박스에 {}개를 추가했습니다 (파일은 원래 위치 유지)", "{} éléments ajoutés à la boîte (fichiers en place)", "В блок добавлено {} (файлы на месте)"),
    e!("这些文件已经在桌面上了", "These files are already on the desktop", "これらのファイルは既にデスクトップにあります", "이 파일들은 이미 데스크톱에 있습니다", "Ces fichiers sont déjà sur le bureau", "Эти файлы уже на рабочем столе"),
    e!("「此电脑」「回收站」是系统项，不能放进盒子；可拖到桌面空格", "\"This PC\" and \"Recycle Bin\" are system items and cannot go into boxes; drag them to an empty cell", "「PC」「ごみ箱」はシステム項目のためボックスに入れられません。デスクトップの空きセルへドラッグしてください", "'내 PC'와 '휴지통'은 시스템 항목이라 박스에 넣을 수 없습니다. 데스크톱 빈 칸으로 끌어다 놓으세요", "« Ce PC » et « Corbeille » sont des éléments système ; glissez-les vers une case vide", "«Этот компьютер» и «Корзина» — системные элементы; перетащите их в пустую ячейку"),
    e!("已加入盒子（文件保持原位）", "Added to the box (files stay put)", "ボックスに追加しました（ファイルは元のまま）", "박스에 추가했습니다 (파일은 원래 위치 유지)", "Ajouté à la boîte (fichiers en place)", "Добавлено в блок (файлы на месте)"),
    e!("当前已是自动排列", "Already auto-arranged", "すでに自動整列です", "이미 자동 정렬 상태입니다", "Déjà aligné automatiquement", "Уже авторазмещено"),
    e!("已恢复自动排列：图标按当前排序紧凑排列", "Auto-arrange restored: icons are packed in the current order", "自動整列に戻しました。現在の順序で詰めて並べます", "자동 정렬을 복원했습니다. 현재 순서로 빈틈없이 배치합니다", "Alignement auto rétabli : icônes compactées dans l'ordre actuel", "Авторазмещение восстановлено: значки упакованы в текущем порядке"),
    e!("棋盘摆放已启用：直接拖到任意格即可固定位置", "Free placement is on: drag to any cell to pin it", "自由配置を有効にしました。任意のセルへドラッグして固定できます", "자유 배치를 사용합니다. 원하는 칸으로 끌어 고정하세요", "Placement libre activé : glissez vers une case pour la fixer", "Свободное размещение включено: перетащите в ячейку, чтобы закрепить"),
    e!("桌面尚未就绪，请稍后再启用棋盘摆放", "The desktop isn't ready; enable free placement later", "デスクトップの準備ができていません。後で自由配置を有効にしてください", "데스크톱이 준비되지 않았습니다. 나중에 자유 배치를 켜세요", "Le bureau n'est pas prêt ; activez le placement libre plus tard", "Рабочий стол не готов; включите свободное размещение позже"),
    e!("已启用棋盘摆放：拖到任意格即可固定位置", "Free placement enabled: drag to any cell to pin it", "自由配置を有効にしました。任意のセルへドラッグして固定できます", "자유 배치를 켰습니다. 원하는 칸으로 끌어 고정하세요", "Placement libre activé : glissez vers une case pour la fixer", "Свободное размещение включено: перетащите в ячейку, чтобы закрепить"),
    e!("桌面尚未就绪，已取消移动", "The desktop isn't ready; move cancelled", "デスクトップの準備ができていないため移動を中止しました", "데스크톱이 준비되지 않아 이동을 취소했습니다", "Le bureau n'est pas prêt ; déplacement annulé", "Рабочий стол не готов; перемещение отменено"),
    e!("未落在桌面格子上，已取消移动", "Not dropped on a desktop cell; move cancelled", "デスクトップのセル上ではないため移動を中止しました", "데스크톱 칸에 놓이지 않아 이동을 취소했습니다", "Dépôt hors d'une case ; déplacement annulé", "Сброс не на ячейку; перемещение отменено"),
    e!("已移动到空格", "Moved to an empty cell", "空きセルへ移動しました", "빈 칸으로 이동했습니다", "Déplacé vers une case vide", "Перемещено в пустую ячейку"),
    e!("已交换「{}」与「{}」的位置", "Swapped \"{}\" and \"{}\"", "「{}」と「{}」の位置を入れ替えました", "\"{}\"와 \"{}\"의 위치를 바꿨습니다", "« {} » et « {} » échangés", "«{}» и «{}» поменялись местами"),
    e!("已在落点新建盒子并收纳 {} 项", "Created a box at the drop point with {} items", "ドロップ位置にボックスを作成し、{} 件を収納しました", "놓은 위치에 박스를 만들고 {}개를 담았습니다", "Boîte créée au point de dépôt avec {} éléments", "Создан блок в точке сброса с {} элементами"),
    e!("盒子 {}", "Box {}", "ボックス {}", "박스 {}", "Boîte {}", "Блок {}"),
    e!("待办盒 {}", "ToDo box {}", "ToDo ボックス {}", "할 일 박스 {}", "Boîte ToDo {}", "Блок задач {}"),
    e!("DeskNeat · 桌面整理与剪贴板", "DeskNeat · Desktop organizer & clipboard", "DeskNeat · デスクトップ整理とクリップボード", "DeskNeat · 데스크톱 정리 및 클립보드", "DeskNeat · Bureau et presse-papiers", "DeskNeat · Рабочий стол и буфер обмена"),
    e!("隐藏桌面整理层", "Hide desktop layer", "デスクトップ整理レイヤーを隠す", "데스크톱 정리 레이어 숨기기", "Masquer la couche de bureau", "Скрыть слой рабочего стола"),
    e!("恢复剪贴板记录", "Resume clipboard recording", "クリップボードの記録を再開", "클립보드 기록 재개", "Reprendre l'enregistrement", "Возобновить запись буфера"),
    e!("暂停剪贴板记录", "Pause clipboard recording", "クリップボードの記録を一時停止", "클립보드 기록 일시정지", "Mettre en pause l'enregistrement", "Приостановить запись буфера"),
    e!("新建倒计时", "New countdown", "新規タイマー", "새 카운트다운", "Nouveau compte à rebours", "Новый таймер"),
    e!("退出 DeskNeat", "Quit DeskNeat", "DeskNeat を終了", "DeskNeat 종료", "Quitter DeskNeat", "Выйти из DeskNeat"),
    e!("重新加载桌面", "Reload desktop", "デスクトップを再読み込み", "데스크톱 다시 불러오기", "Recharger le bureau", "Перезагрузить рабочий стол"),
    e!("撤销上一步移动", "Undo last move", "直前の移動を元に戻す", "마지막 이동 실행 취소", "Annuler le dernier déplacement", "Отменить последнее перемещение"),
    e!("显示/隐藏整理层", "Show/hide layer", "整理レイヤーの表示/非表示", "정리 레이어 표시/숨기기", "Afficher/masquer la couche", "Показать/скрыть слой"),
    e!("文本文档(D)", "Text Document(D)", "テキスト文書(D)", "텍스트 문서(D)", "Document texte(D)", "Текстовый документ(D)"),
    e!("（灰置项暂不可用：未连接到真实桌面宿主）", "(Unavailable: not connected to the real desktop host)", "（使用不可：実際のデスクトップホストに接続されていません）", "(사용 불가: 실제 데스크톱 호스트에 연결되지 않음)", "(Indisponible : hôte de bureau réel non connecté)", "(Недоступно: нет подключения к реальному рабочему столу)"),
    e!("新建文本文档", "New Text Document", "新しいテキスト文書", "새 텍스트 문서", "Nouveau document texte", "Новый текстовый документ"),
    e!("新建文件夹", "New folder", "新しいフォルダー", "새 폴더", "Nouveau dossier", "Новая папка"),
    e!("常用", "Frequent", "よく使う", "자주 씀", "Fréquents", "Часто"),
    e!("应用", "Apps", "アプリ", "앱", "Applications", "Приложения"),
    e!("DeskNeat · 启动台", "DeskNeat · Launcher", "DeskNeat · ランチャー", "DeskNeat · 런처", "DeskNeat · Lanceur", "DeskNeat · Лаунчер"),
    e!("搜索应用…", "Search apps…", "アプリを検索…", "앱 검색…", "Rechercher des applications…", "Поиск приложений…"),
    e!("按 Esc 退出", "Press Esc to exit", "Esc で終了", "Esc로 종료", "Échap pour quitter", "Esc — выйти"),
    e!("从启动台隐藏", "Hide from launcher", "ランチャーから隠す", "런처에서 숨기기", "Masquer du lanceur", "Скрыть из лаунчера"),
    e!("已从启动台隐藏，可在设置中恢复", "Hidden from the launcher; restore it in Settings", "ランチャーから隠しました。設定で復元できます", "런처에서 숨겼습니다. 설정에서 복원할 수 있습니다", "Masqué du lanceur ; restaurez-le dans les réglages", "Скрыто из лаунчера; вернуть можно в настройках"),
    e!("已加入 {} 项；{} 个系统项未移动（文件保持原位）", "Added {} items; {} system items not moved (files stay put)", "{} 件を追加；システム項目 {} 件は移動していません（ファイルは元のまま）", "{}개 추가; 시스템 항목 {}개는 이동하지 않았습니다 (파일은 원래 위치 유지)", "{} éléments ajoutés ; {} éléments système non déplacés (fichiers en place)", "Добавлено {}; системных элементов не перемещено: {} (файлы на месте)"),
    e!("「此电脑」「回收站」是系统项，不能放进盒子", "\"This PC\" and \"Recycle Bin\" are system items and cannot go into boxes", "「PC」「ごみ箱」はシステム項目のためボックスに入れられません", "'내 PC'와 '휴지통'은 시스템 항목이라 박스에 넣을 수 없습니다", "« Ce PC » et « Corbeille » sont des éléments système et ne peuvent pas aller dans une boîte", "«Этот компьютер» и «Корзина» — системные элементы, их нельзя положить в блок"),
    e!("「此电脑」「回收站」是系统项，不能收进盒子；可拖到空格或改用交换位置", "\"This PC\" and \"Recycle Bin\" are system items and cannot go into boxes; drag them to an empty cell or swap", "「PC」「ごみ箱」はシステム項目のためボックスに入れられません。空きセルへドラッグするか入れ替えてください", "'내 PC'와 '휴지통'은 시스템 항목이라 박스에 넣을 수 없습니다. 빈 칸으로 끌거나 교체하세요", "« Ce PC » et « Corbeille » sont des éléments système ; glissez-les vers une case vide ou échangez", "«Этот компьютер» и «Корзина» — системные элементы; перетащите в пустую ячейку или поменяйте местами"),
    // ── 提醒气泡 / 托盘 / 状态 ──────────────────────────────────────────
    e!("待办到期", "ToDo due", "ToDo の期限", "할 일 기한", "ToDo échu", "Срок задачи"),
    e!("{} 项待办到期", "{} ToDos due", "ToDo {} 件が期限です", "할 일 {}개 기한 도래", "{} ToDos échus", "Истекло задач: {}"),
    e!("{}\n…等 {} 项", "{}\n…and {} more", "{}\n…ほか {} 件", "{}\n…외 {}개", "{}\n…et {} de plus", "{}\n…и ещё {}"),
    e!("已开始记录剪贴板", "Clipboard recording started", "クリップボードの記録を開始しました", "클립보드 기록을 시작했습니다", "Enregistrement du presse-papiers démarré", "Запись буфера начата"),
    e!("已暂停记录剪贴板", "Clipboard recording paused", "クリップボードの記録を一時停止しました", "클립보드 기록을 일시정지했습니다", "Enregistrement du presse-papiers en pause", "Запись буфера приостановлена"),
    e!("已暂停剪贴板记录", "Clipboard recording paused", "クリップボードの記録を一時停止しました", "클립보드 기록을 일시정지했습니다", "Enregistrement du presse-papiers en pause", "Запись буфера приостановлена"),
    e!("已恢复剪贴板记录", "Clipboard recording resumed", "クリップボードの記録を再開しました", "클립보드 기록을 재개했습니다", "Enregistrement du presse-papiers repris", "Запись буфера возобновлена"),
    e!("已复制到剪贴板", "Copied to the clipboard", "クリップボードにコピーしました", "클립보드에 복사했습니다", "Copié dans le presse-papiers", "Скопировано в буфер"),
    e!("复制失败：{}", "Copy failed: {}", "コピーに失敗：{}", "복사 실패: {}", "Échec de la copie : {}", "Не удалось скопировать: {}"),
    e!("已粘贴到目标窗口", "Pasted into the target window", "対象ウィンドウに貼り付けました", "대상 창에 붙여넣었습니다", "Collé dans la fenêtre cible", "Вставлено в целевое окно"),
    e!("粘贴失败：{}", "Paste failed: {}", "貼り付けに失敗：{}", "붙여넣기 실패: {}", "Échec du collage : {}", "Не удалось вставить: {}"),
    e!("撤销失败：{}", "Undo failed: {}", "元に戻せませんでした：{}", "실행 취소 실패: {}", "Échec de l'annulation : {}", "Не удалось отменить: {}"),
    e!("未知错误", "Unknown error", "不明なエラー", "알 수 없는 오류", "Erreur inconnue", "Неизвестная ошибка"),
    e!("本应用删除", "Deleted by this app", "このアプリで削除", "이 앱에서 삭제", "Supprimé par cette app", "Удалено этим приложением"),
    e!("文件已删除", "File deleted", "ファイルが削除されました", "파일이 삭제되었습니다", "Fichier supprimé", "Файл удалён"),
    e!("桌面文件消失", "Desktop file disappeared", "デスクトップのファイルが消えました", "데스크톱 파일이 사라졌습니다", "Fichier du bureau disparu", "Файл рабочего стола исчез"),
    e!("源已不存在", "Source no longer exists", "コピー元が存在しません", "원본이 존재하지 않습니다", "La source n'existe plus", "Источник больше не существует"),
    e!("新预览", "New preview", "新しいプレビュー", "새 미리보기", "Nouvel aperçu", "Новый предпросмотр"),
    e!("选中项已失效", "The selected item is gone", "選択項目は無効です", "선택한 항목이 유효하지 않습니다", "L'élément sélectionné n'existe plus", "Выбранный элемент больше не существует"),
    e!("文件已不在桌面目录", "The file is no longer in the desktop folder", "ファイルがデスクトップフォルダーにありません", "파일이 데스크톱 폴더에 없습니다", "Le fichier n'est plus dans le dossier du bureau", "Файла больше нет в папке рабочего стола"),
    e!("{} 个引用已失效（源文件不存在或不可读）", "{} references are invalid (missing or unreadable source)", "{} 件の参照が無効です（コピー元が存在しないか読み取れません）", "참조 {}개가 유효하지 않습니다 (원본이 없거나 읽을 수 없음)", "{} références invalides (source absente ou illisible)", "Недействительных ссылок: {} (источник отсутствует или не читается)"),
    e!("把桌面图标拖进盒子即可收纳（文件保持原位）", "Drag desktop icons into a box to store them (files stay put)", "デスクトップのアイコンをボックスへドラッグして収納できます（ファイルは元のまま）", "데스크톱 아이콘을 박스로 끌어 담으세요 (파일은 원래 위치 유지)", "Glissez des icônes dans une boîte pour les ranger (fichiers en place)", "Перетащите значки в блок (файлы остаются на месте)"),
    e!("{} 个引用已失效", "{} references are invalid", "{} 件の参照が無効です", "참조 {}개가 유효하지 않습니다", "{} références invalides", "Недействительных ссылок: {}"),
    e!("该分类下暂无项目", "No items in this category", "この分類には項目がありません", "이 분류에는 항목이 없습니다", "Aucun élément dans cette catégorie", "В этой категории пусто"),
    e!("把文件拖进来试试", "Drag files here to try", "ファイルをここへドラッグしてください", "여기로 파일을 끌어 보세요", "Glissez des fichiers ici", "Перетащите сюда файлы"),
    e!("剪贴板历史为空，复制内容后自动出现", "Clipboard history is empty; copy something to see it here", "クリップボード履歴は空です。コピーするとここに表示されます", "클립보드 기록이 비어 있습니다. 복사하면 여기에 표시됩니다", "L'historique est vide ; copiez du contenu pour le voir ici", "История пуста; скопируйте что-нибудь"),
    e!("来源未知", "Unknown source", "コピー元不明", "출처 알 수 없음", "Source inconnue", "Источник неизвестен"),
    e!("来源 {}", "From {}", "コピー元 {}", "출처 {}", "Source {}", "Источник: {}"),
    e!("剪贴板盒只放剪贴板条目，不收文件", "The clipboard box only holds clipboard entries, not files", "クリップボードボックスはクリップボード項目専用で、ファイルは入れられません", "클립보드 박스에는 클립보드 항목만 넣을 수 있습니다", "La boîte presse-papiers n'accepte que des entrées, pas des fichiers", "В блок буфера можно класть только записи, не файлы"),
    e!("待办盒只放待办，不收文件", "The ToDo box only holds ToDos, not files", "ToDo ボックスは ToDo 専用で、ファイルは入れられません", "할 일 박스에는 할 일만 넣을 수 있습니다", "La boîte ToDo n'accepte que des ToDos, pas des fichiers", "В блок задач можно класть только задачи, не файлы"),
    e!("该盒子不收文件", "This box does not accept files", "このボックスはファイルを受け付けません", "이 박스는 파일을 받지 않습니다", "Cette boîte n'accepte pas les fichiers", "Этот блок не принимает файлы"),
    e!("「文件」盒子只收文件，不收文件夹", "The File box accepts files, not folders", "「ファイル」ボックスはファイル専用で、フォルダーは入れられません", "'파일' 박스는 파일만 받고 폴더는 받지 않습니다", "La boîte Fichiers accepte les fichiers, pas les dossiers", "Блок «Файлы» принимает файлы, но не папки"),
    e!("「目录」盒子只收文件夹，不收文件", "The Folder box accepts folders, not files", "「フォルダー」ボックスはフォルダー専用で、ファイルは入れられません", "'폴더' 박스는 폴더만 받고 파일은 받지 않습니다", "La boîte Dossiers accepte les dossiers, pas les fichiers", "Блок «Папки» принимает папки, но не файлы"),
    e!("已移出 {} 项到桌面{}（文件保持原位）", "Removed {} items to the desktop{} (files stay put)", "{} 件をデスクトップへ出しました{}（ファイルは元のまま）", "{}개를 데스크톱으로 뺐습니다{} (파일은 원래 위치 유지)", "{} éléments retirés vers le bureau{} (fichiers en place)", "Убрано {} на рабочий стол{} (файлы на месте)"),
    e!("空格", " empty cell", " 空きセル", " 빈 칸", " (case vide)", " (пустая ячейка)"),
    e!("已移动 {} 项到目标盒子；{} 个系统项未移动（文件保持原位）", "Moved {} items to the target box; {} system items not moved (files stay put)", "{} 件を目的のボックスへ移動；システム項目 {} 件は移動していません（ファイルは元のまま）", "{}개를 대상 박스로 이동; 시스템 항목 {}개는 이동하지 않았습니다 (파일은 원래 위치 유지)", "{} éléments déplacés ; {} éléments système non déplacés (fichiers en place)", "Перемещено {}; системных элементов не перемещено: {} (файлы на месте)"),
    // ── 预览面板 / 盒子悬停提示 ─────────────────────────────────────────
    e!("关闭", "Close", "閉じる", "닫기", "Fermer", "Закрыть"),
    e!("正在读取…", "Loading…", "読み込み中…", "읽는 중…", "Chargement…", "Загрузка…"),
    e!("目录", "Folder", "フォルダー", "폴더", "Dossier", "Папка"),
    e!("已截断", "Truncated", "切り詰め", "잘림", "Tronqué", "Обрезано"),
    e!("压缩包没有可列出的条目", "The archive has no listable entries", "アーカイブに一覧できる項目がありません", "압축 파일에 나열할 항목이 없습니다", "L'archive ne contient aucune entrée", "В архиве нет записей"),
    e!("正在生成缩略图…", "Generating thumbnail…", "サムネイルを生成中…", "썸네일 생성 중…", "Génération de la vignette…", "Создание миниатюры…"),
    e!("复制全文 (Ctrl+C)", "Copy all (Ctrl+C)", "全文をコピー (Ctrl+C)", "전체 복사 (Ctrl+C)", "Tout copier (Ctrl+C)", "Копировать всё (Ctrl+C)"),
    e!("空格 / Esc 关闭", "Space / Esc to close", "スペース / Esc で閉じる", "스페이스 / Esc 닫기", "Espace / Échap pour fermer", "Пробел / Esc — закрыть"),
    e!("盒子配色：点击更换颜色与透明度", "Box color: click to change color and opacity", "ボックスの配色：クリックで色と透明度を変更", "박스 색상: 클릭하여 색과 투명도 변경", "Couleur de la boîte : cliquez pour modifier", "Цвет блока: нажмите, чтобы изменить"),
    e!("已锁定：拖动与缩放已禁用", "Locked: dragging and resizing disabled", "ロック中：ドラッグとサイズ変更は無効", "잠김: 드래그와 크기 조절 사용 안 함", "Verrouillée : déplacement et redimensionnement désactivés", "Закреплён: перемещение и размер отключены"),
    e!("未锁定：可拖动与缩放", "Unlocked: can drag and resize", "ロック解除：ドラッグとサイズ変更が可能", "잠금 해제: 드래그와 크기 조절 가능", "Déverrouillée : déplacement et redimensionnement possibles", "Откреплён: можно перемещать и менять размер"),
    // ── 改名校验 ────────────────────────────────────────────────────────
    e!("名称不能为空或纯空白", "The name cannot be empty or blank", "名前を空または空白だけにはできません", "이름은 비우거나 공백만 둘 수 없습니다", "Le nom ne peut pas être vide", "Имя не может быть пустым"),
    e!("名称过长（最多 40 个字符）", "The name is too long (max 40 characters)", "名前が長すぎます（最大 40 文字）", "이름이 너무 깁니다 (최대 40자)", "Nom trop long (40 caractères max)", "Слишком длинное имя (до 40 символов)"),
    e!("名称包含不可见控制字符", "The name contains invisible control characters", "名前に不可視の制御文字が含まれています", "이름에 보이지 않는 제어 문자가 있습니다", "Le nom contient des caractères de contrôle invisibles", "Имя содержит невидимые управляющие символы"),
    e!("名称不能为空", "The name cannot be empty", "名前を空にはできません", "이름을 비울 수 없습니다", "Le nom ne peut pas être vide", "Имя не может быть пустым"),
    e!("名称包含非法字符 < > : \" / \\ | ? *", "The name contains illegal characters < > : \" / \\ | ? *", "名前に不正な文字が含まれています < > : \" / \\ | ? *", "이름에 사용할 수 없는 문자가 있습니다 < > : \" / \\ | ? *", "Le nom contient des caractères interdits < > : \" / \\ | ? *", "Имя содержит недопустимые символы < > : \" / \\ | ? *"),
    e!("名称不能以点或空格结尾", "The name cannot end with a dot or space", "名前をピリオドや空白で終えることはできません", "이름은 점이나 공백으로 끝날 수 없습니다", "Le nom ne peut pas finir par un point ou une espace", "Имя не может заканчиваться точкой или пробелом"),
    e!("该名称是 Windows 保留设备名", "That name is a reserved Windows device name", "その名前は Windows の予約デバイス名です", "예약된 Windows 장치 이름입니다", "Ce nom est un nom de périphérique réservé par Windows", "Это зарезервированное имя устройства Windows"),
    e!("名称不能以空格结尾", "The name cannot end with a space", "名前を空白で終えることはできません", "이름은 공백으로 끝날 수 없습니다", "Le nom ne peut pas finir par une espace", "Имя не может заканчиваться пробелом"),
    e!("已存在同名项目「{}」", "An item named \"{}\" already exists", "「{}」という名前の項目が既にあります", "\"{}\" 이름의 항목이 이미 있습니다", "Un élément nommé « {} » existe déjà", "Элемент с именем «{}» уже существует"),
    e!("无权限，或文件为只读/正被占用", "Access denied, or the file is read-only/in use", "権限がないか、ファイルが読み取り専用/使用中です", "권한이 없거나 파일이 읽기 전용/사용 중입니다", "Accès refusé, ou fichier en lecture seule/utilisé", "Нет доступа либо файл только для чтения/занят"),
    e!("文件正被其他程序占用", "The file is in use by another program", "ファイルが他のプログラムで使用中です", "파일이 다른 프로그램에서 사용 중입니다", "Le fichier est utilisé par un autre programme", "Файл занят другой программой"),
    e!("目标名称已存在", "The target name already exists", "対象の名前が既に存在します", "대상 이름이 이미 있습니다", "Le nom cible existe déjà", "Целевое имя уже существует"),
    e!("路径不存在", "The path does not exist", "パスが存在しません", "경로가 존재하지 않습니다", "Le chemin n'existe pas", "Путь не существует"),
    e!("重命名失败：{}（{}）", "Rename failed: {} ({})", "名前の変更に失敗：{}（{}）", "이름 바꾸기 실패: {} ({})", "Échec du renommage : {} ({})", "Не удалось переименовать: {} ({})"),
    e!("配置提示：{}", "Config notice: {}", "設定の注意：{}", "설정 알림: {}", "Avis de configuration : {}", "Уведомление конфигурации: {}"),
    e!("{} 个盒子引用已失效（源文件可能已被移动或删除）", "{} box references are invalid (the source may have been moved or deleted)", "ボックスの参照 {} 件が無効です（コピー元が移動または削除された可能性）", "박스 참조 {}개가 유효하지 않습니다 (원본이 이동되었거나 삭제되었을 수 있음)", "{} références de boîte invalides (source déplacée ou supprimée)", "Недействительных ссылок блока: {} (источник мог быть перемещён или удалён)"),
    e!("此电脑", "This PC", "PC", "내 PC", "Ce PC", "Этот компьютер"),
    e!("回收站", "Recycle Bin", "ごみ箱", "휴지통", "Corbeille", "Корзина"),
    e!("日期或时刻无效：日期用 YYYY-MM-DD，时刻用 HH:MM", "Invalid date or time: use YYYY-MM-DD for dates and HH:MM for times", "日付または時刻が無効です。日付は YYYY-MM-DD、時刻は HH:MM を使用してください", "날짜 또는 시각이 잘못되었습니다. 날짜는 YYYY-MM-DD, 시각은 HH:MM을 사용하세요", "Date ou heure invalide : YYYY-MM-DD et HH:MM", "Неверная дата или время: дата — YYYY-MM-DD, время — HH:MM"),
    // ── 待办到期文案 ────────────────────────────────────────────────────
    e!("请输入日期，如 11-20 14:30 或 明天 09:00", "Enter a date, e.g. 11-20 14:30 or tomorrow 09:00", "日付を入力してください（例：11-20 14:30、明日 09:00）", "날짜를 입력하세요 (예: 11-20 14:30, 내일 09:00)", "Saisissez une date, ex. 11-20 14:30 ou demain 09:00", "Введите дату, напр. 11-20 14:30 или завтра 09:00"),
    e!("年份需在 1900-9999 之间（输入 {}）", "The year must be between 1900 and 9999 (input: {})", "年は 1900〜9999 の範囲で指定してください（入力：{}）", "연도는 1900~9999 사이여야 합니다 (입력: {})", "L'année doit être entre 1900 et 9999 (saisie : {})", "Год должен быть от 1900 до 9999 (введено: {})"),
    e!("月份需在 1-12 之间（输入 {}）", "The month must be between 1 and 12 (input: {})", "月は 1〜12 の範囲で指定してください（入力：{}）", "월은 1~12 사이여야 합니다 (입력: {})", "Le mois doit être entre 1 et 12 (saisie : {})", "Месяц должен быть от 1 до 12 (введено: {})"),
    e!("{} 年 {} 月没有 {} 日", "{} has no day {} in month {}", "{} 年 {} 月に {} 日はありません", "{}년 {}월에는 {}일이 없습니다", "{} n'a pas de jour {} au mois {}", "В {} году в месяце {} нет дня {}"),
    e!("{} 月没有 {} 日", "Month {} has no day {}", "{} 月に {} 日はありません", "{}월에는 {}일이 없습니다", "Le mois {} n'a pas de jour {}", "В месяце {} нет дня {}"),
    e!("日期需在 1-31 之间（输入 {}）", "The day must be between 1 and 31 (input: {})", "日は 1〜31 の範囲で指定してください（入力：{}）", "일은 1~31 사이여야 합니다 (입력: {})", "Le jour doit être entre 1 et 31 (saisie : {})", "День должен быть от 1 до 31 (введено: {})"),
    e!("无法识别「{}」，可试试 11-20 14:30 或 明天 09:00", "Could not parse \"{}\"; try 11-20 14:30 or tomorrow 09:00", "「{}」を解釈できません。11-20 14:30 や明日 09:00 をお試しください", "\"{}\"을(를) 해석할 수 없습니다. 11-20 14:30 또는 내일 09:00을 사용해 보세요", "Impossible d'interpréter « {} » ; essayez 11-20 14:30 ou demain 09:00", "Не удалось разобрать «{}»; попробуйте 11-20 14:30 или завтра 09:00"),
    e!("即将到期", "Due soon", "まもなく期限", "곧 기한", "Bientôt échu", "Срок скоро"),
    e!("刚刚到期", "Just due", "たった今期限", "방금 기한", "Vient d'échoir", "Срок только что"),
    e!("{} 分钟后", "In {} min", "{} 分後", "{}분 후", "Dans {} min", "Через {} мин"),
    e!("{} 小时后", "In {} h", "{} 時間後", "{}시간 후", "Dans {} h", "Через {} ч"),
    e!("{} 天后", "In {} d", "{} 日後", "{}일 후", "Dans {} j", "Через {} д"),
    e!("已逾期 {} 分钟", "{} min overdue", "{} 分超過", "{}분 초과", "En retard de {} min", "Просрочено на {} мин"),
    e!("已逾期 {} 小时", "{} h overdue", "{} 時間超過", "{}시간 초과", "En retard de {} h", "Просрочено на {} ч"),
    e!("已逾期 {} 天", "{} d overdue", "{} 日超過", "{}일 초과", "En retard de {} j", "Просрочено на {} д"),
    e!("每 {}h", "Every {}h", "{} 時間ごと", "{}시간마다", "Toutes les {} h", "Каждые {} ч"),
    e!("每 {}m", "Every {}m", "{} 分ごと", "{}분마다", "Toutes les {} min", "Каждые {} мин"),
    // ── 时钟 / 倒计时显示 ───────────────────────────────────────────────
    e!("{}月{}日 {}", "{}/{} {}", "{}月{}日 {}", "{}월 {}일 {}", "{}/{} {}", "{} {} {}"),
    e!("{}月{}日", "{}/{}", "{}月{}日", "{}월 {}일", "{}/{}", "{} {}"),
    e!("周日", "Sun", "日", "일", "Dim", "Вс"),
    e!("周一", "Mon", "月", "월", "Lun", "Пн"),
    e!("周二", "Tue", "火", "화", "Mar", "Вт"),
    e!("周三", "Wed", "水", "수", "Mer", "Ср"),
    e!("周四", "Thu", "木", "목", "Jeu", "Чт"),
    e!("周五", "Fri", "金", "금", "Ven", "Пт"),
    e!("周六", "Sat", "土", "토", "Sam", "Сб"),
    e!("最多同时 {} 个倒计时", "Up to {} timers at once", "タイマーは同時に最大 {} 個", "타이머는 최대 {}개 동시 사용", "Jusqu'à {} minuteurs à la fois", "Не более {} таймеров одновременно"),
    e!("天", "d", "日", "일", "j", "д"),
    e!("时", "h", "時", "시", "h", "ч"),
    e!("分", "m", "分", "분", "min", "мин"),
    e!("秒", "s", "秒", "초", "s", "с"),
    e!("已暂停", "Paused", "一時停止中", "일시정지됨", "En pause", "Пауза"),
    // ── 宠物气泡与右键菜单 ──────────────────────────────────────────────
    e!("…等 {} 项", "…and {} more", "…ほか {} 件", "…외 {}개", "…et {} de plus", "…и ещё {}"),
    e!("安静 1 小时", "Quiet for 1 hour", "1 時間静かに", "1시간 조용히", "Silencieux 1 h", "Тихо 1 час"),
    e!("取消安静", "Cancel quiet mode", "静かにするのを解除", "조용히 해제", "Annuler le mode silencieux", "Отменить тишину"),
    e!("查看待办", "View ToDos", "ToDo を見る", "할 일 보기", "Voir les ToDo", "Задачи"),
    e!("知道了", "Got it", "了解", "확인", "Compris", "Понятно"),
    e!("隐藏宠物", "Hide pet", "ペットを隠す", "펫 숨기기", "Masquer la mascotte", "Скрыть питомца"),
    e!("打开设置", "Open settings", "設定を開く", "설정 열기", "Ouvrir les réglages", "Открыть настройки"),
    e!("刚才有 {} 项待办到期", "{} ToDos were due", "先ほど ToDo {} 件が期限でした", "방금 할 일 {}개 기한 도래", "{} ToDos étaient échus", "Только что истекло задач: {}"),
    e!("宠物已安静 1 小时，期间不弹到期提示", "The pet is quiet for 1 hour; due alerts are paused", "ペットは 1 時間静かです。期限通知は表示されません", "펫이 1시간 조용히 합니다. 기한 알림이 표시되지 않습니다", "La mascotte est silencieuse pendant 1 h ; les alertes sont suspendues", "Питомец молчит 1 час; уведомления о сроках не показываются"),
    e!("已取消安静", "Quiet mode cancelled", "静かにするのを解除しました", "조용히 하기를 취소했습니다", "Mode silencieux annulé", "Тишина отменена"),
    e!("当前没有待办盒", "There is no ToDo box", "ToDo ボックスがありません", "할 일 박스가 없습니다", "Aucune boîte ToDo", "Блока задач нет"),
    e!("桌面宠物已隐藏（可在设置页重新启用）", "Desktop pet hidden (re-enable it in Settings)", "デスクトップペットを隠しました（設定で再度有効にできます）", "데스크톱 펫을 숨겼습니다 (설정에서 다시 켤 수 있음)", "Mascotte masquée (réactivez-la dans les réglages)", "Питомец скрыт (включите снова в настройках)"),
    e!("读取失败：{}", "Read failed: {}", "読み込みに失敗：{}", "읽기 실패: {}", "Échec de la lecture : {}", "Не удалось прочитать: {}"),
    e!("解析失败：{}", "Parse failed: {}", "解析に失敗：{}", "구문 분석 실패: {}", "Échec de l'analyse : {}", "Не удалось разобрать: {}"),
    e!("解码失败：{}", "Decode failed: {}", "デコードに失敗：{}", "디코딩 실패: {}", "Échec du décodage : {}", "Не удалось декодировать: {}"),
    e!("{} 解码失败：{}", "Failed to decode {}: {}", "{} のデコードに失敗：{}", "{} 디코딩 실패: {}", "Échec du décodage de {} : {}", "Не удалось декодировать {}: {}"),
    e!("图片全透明（抠图后没有可见像素）", "The image is fully transparent (no visible pixels after keying)", "画像が完全に透明です（背景除去後に可視ピクセルがありません）", "이미지가 완전히 투명합니다 (배경 제거 후 보이는 픽셀 없음)", "L'image est entièrement transparente (aucun pixel visible après détourage)", "Изображение полностью прозрачно (после удаления фона нет пикселей)"),
    e!("没有可用帧", "No usable frames", "利用できるフレームがありません", "사용할 수 있는 프레임이 없습니다", "Aucune image utilisable", "Нет доступных кадров"),
    e!("待机片段没有帧", "The idle clip has no frames", "待機クリップにフレームがありません", "대기 클립에 프레임이 없습니다", "Le clip d'attente n'a aucune image", "В клипе ожидания нет кадров"),
    // ── 预览：类型与文本 / PDF / Office ─────────────────────────────────
    e!("代码", "Code", "コード", "코드", "Code", "Код"),
    e!("二进制", "Binary", "バイナリ", "바이너리", "Binaire", "Двоичный"),
    e!("快捷方式", "Shortcut", "ショートカット", "바로 가기", "Raccourci", "Ярлык"),
    e!("可执行文件", "Executable", "実行ファイル", "실행 파일", "Exécutable", "Исполняемый файл"),
    e!("系统虚拟项目不支持内容预览", "Content preview is not available for system virtual items", "システム仮想項目は内容プレビューに対応していません", "시스템 가상 항목은 내용 미리보기를 지원하지 않습니다", "L'aperçu du contenu n'est pas disponible pour les éléments virtuels système", "Предпросмотр содержимого недоступен для системных виртуальных элементов"),
    e!("文件超过 {}，未抽取正文（显示首页缩略图）", "The file exceeds {}; text was not extracted (showing the first-page thumbnail)", "ファイルが {} を超えるため本文を抽出していません（先頭ページのサムネイルを表示）", "파일이 {}을(를) 초과하여 본문을 추출하지 않았습니다 (첫 페이지 썸네일 표시)", "Le fichier dépasse {} ; le texte n'a pas été extrait (aperçu de la première page)", "Файл больше {}, текст не извлечён (показана миниатюра первой страницы)"),
    e!("{} 页", "{} pages", "{} ページ", "{}페이지", "{} pages", "{} стр."),
    e!("没有可抽取的可读文字（显示首页缩略图）", "No extractable readable text (showing the first-page thumbnail)", "抽出できる可読テキストがありません（先頭ページのサムネイルを表示）", "추출할 수 있는 읽을 수 있는 텍스트가 없습니다 (첫 페이지 썸네일 표시)", "Aucun texte lisible à extraire (aperçu de la première page)", "Нет извлекаемого читаемого текста (показана миниатюра первой страницы)"),
    e!("仅抽取前 {} 页（共 {} 页）", "Only the first {} pages were extracted (of {})", "先頭 {} ページのみ抽出（全 {} ページ）", "앞 {}페이지만 추출됨 (전체 {}페이지)", "Seules les {} premières pages ont été extraites (sur {})", "Извлечены только первые {} страниц (из {})"),
    e!("PDF 文字抽取失败（{}），显示首页缩略图", "PDF text extraction failed ({}); showing the first-page thumbnail", "PDF のテキスト抽出に失敗（{}）。先頭ページのサムネイルを表示", "PDF 텍스트 추출 실패 ({}). 첫 페이지 썸네일 표시", "Échec de l'extraction du texte PDF ({}) ; aperçu de la première page", "Не удалось извлечь текст PDF ({}); показана миниатюра первой страницы"),
    e!("Office 内容抽取失败：{}（可双击用 Office 打开）", "Failed to extract Office content: {} (double-click to open it in Office)", "Office の内容抽出に失敗：{}（ダブルクリックで Office で開けます）", "Office 내용 추출 실패: {} (두 번 클릭하여 Office로 열기)", "Échec de l'extraction du contenu Office : {} (double-cliquez pour l'ouvrir dans Office)", "Не удалось извлечь содержимое Office: {} (дважды щёлкните, чтобы открыть в Office)"),
    e!("无法按文本读取：{}", "Cannot read as text: {}", "テキストとして読み取れません：{}", "텍스트로 읽을 수 없습니다: {}", "Lecture texte impossible : {}", "Не удалось прочитать как текст: {}"),
    e!("内容更像二进制（可打印字符不足 70%）", "The content looks binary (fewer than 70% printable characters)", "内容はバイナリのようです（印刷可能文字が 70% 未満）", "내용이 바이너리로 보입니다 (인쇄 가능 문자 70% 미만)", "Le contenu semble binaire (moins de 70 % de caractères imprimables)", "Содержимое похоже на двоичное (менее 70 % печатных символов)"),
    e!("—— 第 {} 页 ——", "— Page {} —", "—— {} ページ ——", "— {}페이지 —", "— Page {} —", "— Страница {} —"),
    e!("GBK (部分不可解)", "GBK (partially undecodable)", "GBK（一部解読不可）", "GBK (일부 해독 불가)", "GBK (partiellement illisible)", "GBK (частично не декодируется)"),
    e!("\n…（仅列出前 {} 项）", "\n… (only the first {} items are listed)", "\n…（先頭 {} 項目のみ表示）", "\n… (앞 {}개 항목만 표시)", "\n… (seuls les {} premiers éléments sont listés)", "\n… (показаны только первые {})"),
    e!("共 {} 项", "{} items", "全 {} 項目", "총 {}개 항목", "{} éléments", "Всего: {}"),
    e!("正文 word/document.xml", "Body word/document.xml", "本文 word/document.xml", "본문 word/document.xml", "Corps word/document.xml", "Текст word/document.xml"),
    e!("压缩包里没有幻灯片", "The archive contains no slides", "アーカイブにスライドがありません", "압축 파일에 슬라이드가 없습니다", "L'archive ne contient aucune diapositive", "В архиве нет слайдов"),
    e!("{} 页幻灯片", "{} slides", "{} 枚のスライド", "슬라이드 {}장", "{} diapositives", "Слайдов: {}"),
    e!("压缩包里没有工作表", "The archive contains no worksheets", "アーカイブにワークシートがありません", "압축 파일에 워크시트가 없습니다", "L'archive ne contient aucune feuille", "В архиве нет листов"),
    e!("首个工作表，{} 行；共 {} 表", "First worksheet, {} rows; {} sheets total", "先頭のワークシート、{} 行；全 {} シート", "첫 워크시트, {}행; 총 {}개 시트", "Première feuille, {} lignes ; {} feuilles au total", "Первый лист, строк: {}; всего листов: {}"),
    e!("不支持的 Office 类型", "Unsupported Office type", "未対応の Office 形式", "지원하지 않는 Office 형식", "Type Office non pris en charge", "Неподдерживаемый тип Office"),
    e!("缺少 {}", "Missing {}", "{} が見つかりません", "{}이(가) 없습니다", "{} manquant", "Отсутствует {}"),
    // ── 预览：可执行文件 / 快捷方式 ─────────────────────────────────────
    e!("{}：{}", "{}: {}", "{}：{}", "{}: {}", "{} : {}", "{}: {}"),
    e!("架构：{}", "Architecture: {}", "アーキテクチャ：{}", "아키텍처: {}", "Architecture : {}", "Архитектура: {}"),
    e!("位置：{}", "Location: {}", "場所：{}", "위치: {}", "Emplacement : {}", "Расположение: {}"),
    e!("文件说明", "File description", "ファイルの説明", "파일 설명", "Description du fichier", "Описание файла"),
    e!("产品名称", "Product name", "製品名", "제품 이름", "Nom du produit", "Имя продукта"),
    e!("公司", "Company", "会社", "회사", "Société", "Компания"),
    e!("文件版本", "File version", "ファイルバージョン", "파일 버전", "Version du fichier", "Версия файла"),
    e!("产品版本", "Product version", "製品バージョン", "제품 버전", "Version du produit", "Версия продукта"),
    e!("版权", "Copyright", "著作権", "저작권", "Copyright", "Авторские права"),
    e!("该文件没有版本信息", "This file has no version information", "このファイルにはバージョン情報がありません", "이 파일에는 버전 정보가 없습니다", "Ce fichier n'a pas d'informations de version", "У этого файла нет сведений о версии"),
    e!("没有可识别的 PE 头与版本信息", "No recognizable PE header or version information", "認識できる PE ヘッダーやバージョン情報がありません", "인식할 수 있는 PE 헤더와 버전 정보가 없습니다", "Aucun en-tête PE ni information de version reconnaissable", "Нет распознаваемого заголовка PE или сведений о версии"),
    e!("无法读取快捷方式：Shell 链接解析失败（文件可能损坏或被占用）", "Cannot read the shortcut: Shell link parsing failed (the file may be damaged or in use)", "ショートカットを読み取れません：Shell リンクの解析に失敗（ファイルが破損しているか使用中の可能性）", "바로 가기를 읽을 수 없습니다: Shell 링크 구문 분석 실패 (파일이 손상되었거나 사용 중일 수 있음)", "Impossible de lire le raccourci : échec de l'analyse du lien Shell (fichier endommagé ou utilisé)", "Не удалось прочитать ярлык: сбой разбора ссылки Shell (файл повреждён или занят)"),
    e!("目标：{}", "Target: {}", "ターゲット：{}", "대상: {}", "Cible : {}", "Цель: {}"),
    e!("状态：{}", "Status: {}", "状態：{}", "상태: {}", "État : {}", "Состояние: {}"),
    e!("目标：没有文件系统目标（指向 UWP / Shell 命名空间项）", "Target: no file-system target (points to a UWP / Shell namespace item)", "ターゲット：ファイルシステムのターゲットなし（UWP / Shell 名前空間項目を指す）", "대상: 파일 시스템 대상 없음 (UWP / Shell 네임스페이스 항목 가리킴)", "Cible : aucune cible de système de fichiers (pointe vers un élément d'espace de noms UWP / Shell)", "Цель: нет цели в файловой системе (указывает на элемент пространства имён UWP / Shell)"),
    e!("参数：{}", "Arguments: {}", "引数：{}", "인수: {}", "Arguments : {}", "Аргументы: {}"),
    e!("起始位置：{}", "Start in: {}", "開始位置：{}", "시작 위치: {}", "Démarrer dans : {}", "Рабочая папка: {}"),
    e!("备注：{}", "Comment: {}", "コメント：{}", "설명: {}", "Commentaire : {}", "Комментарий: {}"),
    e!("图标：{} (索引 {})", "Icon: {} (index {})", "アイコン：{}（インデックス {}）", "아이콘: {} (색인 {})", "Icône : {} (index {})", "Значок: {} (индекс {})"),
    e!("网址：{}", "URL: {}", "URL：{}", "URL: {}", "URL : {}", "URL: {}"),
    e!("目标存在（目录）", "Target exists (folder)", "ターゲットが存在します（フォルダー）", "대상이 존재합니다 (폴더)", "La cible existe (dossier)", "Цель существует (папка)"),
    e!("目标存在（文件，{}）", "Target exists (file, {})", "ターゲットが存在します（ファイル、{}）", "대상이 존재합니다 (파일, {})", "La cible existe (fichier, {})", "Цель существует (файл, {})"),
    e!("目标不存在（快捷方式已失效）", "Target does not exist (the shortcut is broken)", "ターゲットが存在しません（ショートカットは無効）", "대상이 존재하지 않습니다 (바로 가기가 끊김)", "La cible n'existe pas (raccourci rompu)", "Цель не существует (ярлык недействителен)"),
    // ── 预览：Markdown / 剪贴板条目 ─────────────────────────────────────
    e!("[图片：{}]", "[Image: {}]", "[画像：{}]", "[이미지: {}]", "[Image : {}]", "[Изображение: {}]"),
    e!("图片（{} KB）", "Image ({} KB)", "画像（{} KB）", "이미지 ({} KB)", "Image ({} Ko)", "Изображение ({} КБ)"),
    e!("{} 等 {} 项", "{} and {} more", "{} ほか {} 件", "{} 등 {}개", "{} et {} de plus", "{} и ещё {}"),
    // ── 预览：压缩包清单 ────────────────────────────────────────────────
    e!("{} · {} 个文件 / {} 个目录 · 合计 {}", "{} · {} files / {} folders · {} total", "{} · ファイル {} / フォルダー {} · 合計 {}", "{} · 파일 {} / 폴더 {} · 합계 {}", "{} · {} fichiers / {} dossiers · {} au total", "{} · файлов: {} / папок: {} · всего {}"),
    e!("解压数据超过 {} 的预览上限", "Decompressed data exceeds the {} preview limit", "展開データがプレビュー上限 {} を超えました", "압축 해제 데이터가 미리보기 한도 {}을(를) 초과했습니다", "Les données décompressées dépassent la limite d'aperçu de {}", "Распакованные данные превышают предел предпросмотра {}"),
    e!("无法打开文件：{}", "Cannot open the file: {}", "ファイルを開けません：{}", "파일을 열 수 없습니다: {}", "Impossible d'ouvrir le fichier : {}", "Не удалось открыть файл: {}"),
    e!("ZSTD 解析失败：{}", "ZSTD parse failed: {}", "ZSTD の解析に失敗：{}", "ZSTD 구문 분석 실패: {}", "Échec de l'analyse ZSTD : {}", "Не удалось разобрать ZSTD: {}"),
    e!("；检测到同级 .z01 分卷，分卷 ZIP 无法只读取主卷清单", "; a sibling .z01 volume was found, and a split ZIP cannot be listed from the main volume alone", "；同じ場所に .z01 分卷があるため、分割 ZIP はメイン巻だけでは一覧できません", "; 같은 위치에 .z01 분권이 있어 분할 ZIP은 주 볼륨만으로 목록을 읽을 수 없습니다", " ; un volume .z01 voisin a été détecté ; un ZIP divisé ne peut pas être listé depuis le volume principal seul", "; обнаружен соседний том .z01, список разделённого ZIP нельзя получить только из основного тома"),
    e!("ZIP 解析失败：{}{}", "ZIP parse failed: {}{}", "ZIP の解析に失敗：{}{}", "ZIP 구문 분석 실패: {}{}", "Échec de l'analyse ZIP : {}{}", "Не удалось разобрать ZIP: {}{}"),
    e!("ZIP 条目读取中断：{}", "ZIP entry reading stopped: {}", "ZIP エントリの読み取りが中断：{}", "ZIP 항목 읽기 중단: {}", "Lecture des entrées ZIP interrompue : {}", "Чтение записей ZIP прервано: {}"),
    e!("TAR 解析失败：{}", "TAR parse failed: {}", "TAR の解析に失敗：{}", "TAR 구문 분석 실패: {}", "Échec de l'analyse TAR : {}", "Не удалось разобрать TAR: {}"),
    e!("解压后的内容不是有效的 TAR：{}", "The decompressed content is not a valid TAR: {}", "展開後の内容が有効な TAR ではありません：{}", "압축 해제된 내용이 유효한 TAR이 아닙니다: {}", "Le contenu décompressé n'est pas un TAR valide : {}", "Распакованное содержимое не является корректным TAR: {}"),
    e!("TAR 读取中断：{}", "TAR reading stopped: {}", "TAR の読み取りが中断：{}", "TAR 읽기 중단: {}", "Lecture TAR interrompue : {}", "Чтение TAR прервано: {}"),
    e!("7z 头部已加密，需要密码才能列出内容", "The 7z header is encrypted; a password is required to list the contents", "7z のヘッダーが暗号化されています。内容の一覧にはパスワードが必要です", "7z 헤더가 암호화되어 있습니다. 내용을 나열하려면 암호가 필요합니다", "L'en-tête 7z est chiffré ; un mot de passe est requis pour lister le contenu", "Заголовок 7z зашифрован; для просмотра содержимого нужен пароль"),
    e!("7z 已加密，空密码无法列出内容", "The 7z is encrypted; an empty password cannot list the contents", "7z が暗号化されています。空のパスワードでは内容を一覧できません", "7z이 암호화되어 있습니다. 빈 암호로는 내용을 나열할 수 없습니다", "Le 7z est chiffré ; un mot de passe vide ne permet pas de lister le contenu", "7z зашифрован; с пустым паролем содержимое не отобразить"),
    e!("不是有效的 7z 文件（文件签名不匹配）", "Not a valid 7z file (signature mismatch)", "有効な 7z ファイルではありません（署名が一致しません）", "유효한 7z 파일이 아닙니다 (서명 불일치)", "Fichier 7z invalide (signature incompatible)", "Это не корректный файл 7z (несовпадение подписи)"),
    e!("7z 版本 {}.{} 暂不支持", "7z version {}.{} is not supported yet", "7z バージョン {}.{} は未対応です", "7z 버전 {}.{}은(는) 아직 지원되지 않습니다", "La version 7z {}.{} n'est pas encore prise en charge", "Версия 7z {}.{} пока не поддерживается"),
    e!("7z 解析失败：{}", "7z parse failed: {}", "7z の解析に失敗：{}", "7z 구문 분석 실패: {}", "Échec de l'analyse 7z : {}", "Не удалось разобрать 7z: {}"),
    e!("无法读取文件信息：{}", "Cannot read file information: {}", "ファイル情報を読み取れません：{}", "파일 정보를 읽을 수 없습니다: {}", "Impossible de lire les informations du fichier : {}", "Не удалось прочитать сведения о файле: {}"),
    e!("RAR 体积 {}，超过清单预览上限 {}（RAR 解码需要整包读入内存），请用解压软件查看", "The RAR is {}, exceeding the {} listing limit (RAR decoding loads the whole archive into memory); use an archive tool instead", "RAR のサイズ {} が一覧プレビュー上限 {} を超えています（RAR のデコードはアーカイブ全体をメモリに読み込む必要があります）。解凍ソフトでご覧ください", "RAR 크기 {}이(가) 목록 미리보기 한도 {}을(를) 초과했습니다 (RAR 디코딩은 압축 파일 전체를 메모리에 읽어야 함). 압축 해제 프로그램을 사용하세요", "Le RAR fait {}, au-delà de la limite d'aperçu de {} (le décodage RAR charge toute l'archive en mémoire) ; utilisez un outil d'archivage", "Размер RAR {} превышает предел предпросмотра {} (для декодирования RAR архив целиком загружается в память); используйте архиватор"),
    e!("读取 RAR 失败：{}", "Failed to read the RAR: {}", "RAR の読み取りに失敗：{}", "RAR 읽기 실패: {}", "Échec de la lecture du RAR : {}", "Не удалось прочитать RAR: {}"),
    e!("；检测到分卷 RAR，需要全部分卷才能完整解析", "; a split RAR was detected; all volumes are required for a complete parse", "；分割 RAR を検出しました。完全に解析するにはすべての巻が必要です", "; 분할 RAR이 감지되었습니다. 완전히 분석하려면 모든 볼륨이 필요합니다", " ; un RAR divisé a été détecté ; tous les volumes sont nécessaires pour une analyse complète", "; обнаружен разделённый RAR, для полного разбора нужны все тома"),
    e!("RAR 解析失败：{}（严格模式：{}）{}", "RAR parse failed: {} (strict mode: {}){}", "RAR の解析に失敗：{}（厳格モード：{}）{}", "RAR 구문 분석 실패: {} (엄격 모드: {}){}", "Échec de l'analyse RAR : {} (mode strict : {}){}", "Не удалось разобрать RAR: {} (строгий режим: {}){}"),
    e!("RAR 头部已加密，需要密码才能列出内容", "The RAR header is encrypted; a password is required to list the contents", "RAR のヘッダーが暗号化されています。内容の一覧にはパスワードが必要です", "RAR 헤더가 암호화되어 있습니다. 내용을 나열하려면 암호가 필요합니다", "L'en-tête RAR est chiffré ; un mot de passe est requis pour lister le contenu", "Заголовок RAR зашифрован; для просмотра содержимого нужен пароль"),
    e!("分卷 RAR：当前为第 {} 卷，可能缺少其他卷的条目", "Split RAR: this is volume {}; entries from other volumes may be missing", "分割 RAR：現在は第 {} 巻です。他の巻の項目が欠けている可能性があります", "분할 RAR: 현재 {}번째 볼륨이며 다른 볼륨의 항목이 없을 수 있습니다", "RAR divisé : volume {} ; des éléments d'autres volumes peuvent manquer", "Разделённый RAR: том {}; записи из других томов могут отсутствовать"),
    e!("分卷 RAR：仅列出当前卷可见条目", "Split RAR: only entries visible in this volume are listed", "分割 RAR：この巻で見える項目のみ表示しています", "분할 RAR: 이 볼륨에서 보이는 항목만 나열합니다", "RAR divisé : seuls les éléments visibles dans ce volume sont listés", "Разделённый RAR: показаны только записи этого тома"),
    e!("解压失败：{}", "Decompression failed: {}", "展開に失敗：{}", "압축 해제 실패: {}", "Échec de la décompression : {}", "Не удалось распаковать: {}"),
    e!("单文件压缩，仅含 1 个文件", "Single-file archive containing 1 file", "単一ファイルの圧縮で、ファイルは 1 つだけです", "단일 파일 압축으로 파일이 1개뿐입니다", "Archive à fichier unique contenant 1 fichier", "Однофайловый архив содержит 1 файл"),
    e!("解析超过 6 秒，已停止继续读取", "Parsing exceeded 6 seconds; reading stopped", "解析が 6 秒を超えたため、読み取りを停止しました", "구문 분석이 6초를 초과하여 읽기를 중단했습니다", "L'analyse a dépassé 6 secondes ; la lecture a été arrêtée", "Разбор занял более 6 секунд; чтение остановлено"),
    e!("已截断：仅列出前 {} 项（上限 {} 项 / 单次解析 6 秒）", "Truncated: only the first {} items are listed (limit {} items / 6 s per parse)", "切り詰め：先頭 {} 項目のみ表示（上限 {} 項目 / 1 回の解析で 6 秒）", "잘림: 앞 {}개 항목만 나열됨 (상한 {}개 / 1회 분석 6초)", "Tronqué : seuls les {} premiers éléments sont listés (limite {} éléments / 6 s par analyse)", "Обрезано: показаны только первые {} (предел {} / 6 с на разбор)"),
    e!("{} 个条目包含越界或绝对路径，已折叠为根级条目并标记", "{} entries contain out-of-bounds or absolute paths; they are flattened to root level and flagged", "{} 件の項目に範囲外または絶対パスが含まれるため、ルート階層に折りたたんで印を付けました", "{}개 항목에 범위를 벗어난 경로 또는 절대 경로가 있어 루트 수준으로 접고 표시했습니다", "{} entrées contiennent des chemins hors limites ou absolus ; elles sont ramenées à la racine et signalées", "Записей с выходящими за пределы или абсолютными путями: {}; они свёрнуты на верхний уровень и помечены"),
    e!("{} 个文件名不是 UTF-8，已按替换字符显示", "{} file names are not UTF-8 and are shown with replacement characters", "{} 件のファイル名が UTF-8 ではないため、置換文字で表示しています", "{}개 파일 이름이 UTF-8이 아니어서 대체 문자로 표시합니다", "{} noms de fichiers ne sont pas en UTF-8 et sont affichés avec des caractères de remplacement", "Имён файлов не в UTF-8: {}; показаны с символами замены"),
    e!("{} 个条目已加密，只能看到名称", "{} entries are encrypted; only their names are visible", "{} 件の項目が暗号化されています。名前のみ表示できます", "{}개 항목이 암호화되어 이름만 볼 수 있습니다", "{} entrées sont chiffrées ; seuls leurs noms sont visibles", "Записей зашифровано: {}; видны только их имена"),
    e!("{} 个重复路径条目已跳过", "{} duplicate-path entries were skipped", "重複パスの項目 {} 件をスキップしました", "중복 경로 항목 {}개를 건너뛰었습니다", "{} entrées de chemin dupliqué ont été ignorées", "Пропущено записей с повторяющимся путём: {}"),
    e!("{} 个超长路径已截断为 {} 个字符显示", "{} overly long paths were truncated to {} characters", "{} 件の超長パスを {} 文字に切り詰めて表示しています", "{}개 초과 길이 경로를 {}자로 잘라 표시했습니다", "{} chemins trop longs ont été tronqués à {} caractères", "Слишком длинных путей: {}; обрезаны до {} символов"),
    e!("分卷 ZIP（.z01/.z02…）无法单独读取清单，请提供完整的 .zip 主卷或先合并分卷", "A split ZIP (.z01/.z02…) cannot be listed on its own; provide the complete .zip main volume or merge the volumes first", "分割 ZIP（.z01/.z02…）は単独では一覧できません。完全な .zip メイン巻を指定するか、先に分割を結合してください", "분할 ZIP(.z01/.z02…)은 단독으로 목록을 읽을 수 없습니다. 전체 .zip 주 볼륨을 제공하거나 먼저 분권을 병합하세요", "Un ZIP divisé (.z01/.z02…) ne peut pas être listé seul ; fournissez le volume principal .zip complet ou fusionnez d'abord les volumes", "Разделённый ZIP (.z01/.z02…) нельзя открыть отдельно; укажите полный основной том .zip или сначала объедините тома"),
    e!("旧式分卷 RAR（.r00/.r01…）无法单独读取清单，请从 .rar 主卷开始预览", "An old-style split RAR (.r00/.r01…) cannot be listed on its own; start the preview from the .rar main volume", "旧形式の分割 RAR（.r00/.r01…）は単独では一覧できません。.rar メイン巻からプレビューしてください", "구형 분할 RAR(.r00/.r01…)은 단독으로 목록을 읽을 수 없습니다. .rar 주 볼륨에서 미리보기를 시작하세요", "Un RAR divisé ancien style (.r00/.r01…) ne peut pas être listé seul ; lancez l'aperçu depuis le volume principal .rar", "Разделённый RAR старого формата (.r00/.r01…) нельзя открыть отдельно; начните предпросмотр с основного тома .rar"),
    e!("分卷 7z（.7z.001…）需要合并全部分卷后才能列出清单", "A split 7z (.7z.001…) can only be listed after all volumes are merged", "分割 7z（.7z.001…）はすべての巻を結合しないと一覧できません", "분할 7z(.7z.001…)는 모든 볼륨을 병합해야 목록을 나열할 수 있습니다", "Un 7z divisé (.7z.001…) ne peut être listé qu'après fusion de tous les volumes", "Разделённый 7z (.7z.001…) можно открыть только после объединения всех томов"),
    e!("分卷 ZIP（.zip.001…）需要合并全部分卷后才能列出清单", "A split ZIP (.zip.001…) can only be listed after all volumes are merged", "分割 ZIP（.zip.001…）はすべての巻を結合しないと一覧できません", "분할 ZIP(.zip.001…)는 모든 볼륨을 병합해야 목록을 나열할 수 있습니다", "Un ZIP divisé (.zip.001…) ne peut être listé qu'après fusion de tous les volumes", "Разделённый ZIP (.zip.001…) можно открыть только после объединения всех томов"),
    e!("暂不支持 .lzma / .tlz 清单预览（当前只接入 xz 容器解码器）", ".lzma / .tlz listing preview is not supported yet (only the xz container decoder is wired up)", ".lzma / .tlz の一覧プレビューは未対応です（現在は xz コンテナのデコーダーのみ接続）", ".lzma / .tlz 목록 미리보기는 아직 지원되지 않습니다 (현재 xz 컨테이너 디코더만 연결됨)", "L'aperçu de liste .lzma / .tlz n'est pas encore pris en charge (seul le décodeur de conteneur xz est intégré)", "Предпросмотр списка .lzma / .tlz пока не поддерживается (подключён только декодер контейнера xz)"),
    e!("未识别的压缩格式", "Unrecognized archive format", "認識できない圧縮形式です", "인식할 수 없는 압축 형식입니다", "Format d'archive non reconnu", "Нераспознанный формат архива"),
    e!("  · 加密", "  · encrypted", "  · 暗号化", "  · 암호화", "  · chiffré", "  · зашифровано"),
    e!("  · 越界路径", "  · out-of-bounds path", "  · 範囲外パス", "  · 범위 밖 경로", "  · chemin hors limites", "  · путь вне границ"),
    e!("  · 超长", "  · too long", "  · 長すぎ", "  · 너무 김", "  · trop long", "  · слишком длинный"),
    e!("{} 项", "{} items", "{} 項目", "{}개", "{} éléments", "{} шт."),
    e!("{}（含 NUL 截断）", "{} (truncated at NUL)", "{}（NUL で切り捨て）", "{} (NUL에서 잘림)", "{} (tronqué au NUL)", "{} (обрезано по NUL)"),
    // ── 启动失败与致命错误对话框 ────────────────────────────────────────
    e!("DeskNeat 异常退出", "DeskNeat crashed", "DeskNeat が異常終了しました", "DeskNeat 비정상 종료", "DeskNeat a planté", "DeskNeat аварийно завершился"),
    e!("{}\n\n启动日志：{}", "{}\n\nStartup log: {}", "{}\n\n起動ログ：{}", "{}\n\n시작 로그: {}", "{}\n\nJournal de démarrage : {}", "{}\n\nЖурнал запуска: {}"),
    e!("DeskNeat 启动失败", "DeskNeat failed to start", "DeskNeat の起動に失敗しました", "DeskNeat 시작 실패", "Échec du démarrage de DeskNeat", "DeskNeat не удалось запустить"),
    e!("阶段：{}\n原因：{}\n\n启动日志：{}", "Stage: {}\nReason: {}\n\nStartup log: {}", "段階：{}\n原因：{}\n\n起動ログ：{}", "단계: {}\n원인: {}\n\n시작 로그: {}", "Étape : {}\nCause : {}\n\nJournal de démarrage : {}", "Этап: {}\nПричина: {}\n\nЖурнал запуска: {}"),
    e!("<未能创建启动日志，请检查 %LOCALAPPDATA% 权限>", "<Could not create the startup log; check permissions for %LOCALAPPDATA%>", "<起動ログを作成できません。%LOCALAPPDATA% の権限を確認してください>", "<시작 로그를 만들 수 없습니다. %LOCALAPPDATA% 권한을 확인하세요>", "<Impossible de créer le journal de démarrage ; vérifiez les droits sur %LOCALAPPDATA%>", "<Не удалось создать журнал запуска; проверьте права на %LOCALAPPDATA%>"),
    e!("单实例唤醒", "Single-instance wake-up", "単一インスタンスの起動", "단일 인스턴스 깨우기", "Réveil de l'instance unique", "Пробуждение единственного экземпляра"),
    e!("已检测到 DeskNeat 正在运行，但无法唤醒它（消息窗口无响应）。\n可能是旧实例卡死或隐藏消息窗口创建失败：请在任务管理器结束该进程后重试。", "DeskNeat is already running but could not be woken up (the message window is not responding).\nThe old instance may be hung or its hidden message window failed to create: end that process in Task Manager and try again.", "DeskNeat は既に実行中ですが、起動できませんでした（メッセージウィンドウが応答しません）。\n古いインスタンスがハングしているか、非表示メッセージウィンドウの作成に失敗した可能性があります。タスクマネージャーでそのプロセスを終了してから再試行してください。", "DeskNeat이(가) 이미 실행 중이지만 깨울 수 없습니다 (메시지 창이 응답하지 않음).\n이전 인스턴스가 멈췄거나 숨겨진 메시지 창 생성에 실패했을 수 있습니다. 작업 관리자에서 해당 프로세스를 종료한 후 다시 시도하세요.", "DeskNeat est déjà en cours d'exécution mais n'a pas pu être réveillé (la fenêtre de message ne répond pas).\nL'ancienne instance est peut-être bloquée ou sa fenêtre de message masquée n'a pas pu être créée : terminez ce processus dans le Gestionnaire des tâches et réessayez.", "DeskNeat уже запущен, но разбудить его не удалось (окно сообщений не отвечает).\nВозможно, старый экземпляр завис или его скрытое окно сообщений не создалось: завершите этот процесс в Диспетчере задач и повторите попытку."),
    e!("图形后端(glow)", "Graphics backend (glow)", "グラフィックスバックエンド(glow)", "그래픽 백엔드(glow)", "Backend graphique (glow)", "Графический бэкенд (glow)"),
    e!("无法创建 OpenGL 上下文：\n{}\n\n常见原因：虚拟机/远程桌面只有 Microsoft 基本显示适配器，没有 OpenGL 3.3；或显卡驱动未安装。\n详见 startup.log。", "Could not create an OpenGL context:\n{}\n\nCommon causes: a virtual machine or remote desktop with only the Microsoft Basic Display Adapter (no OpenGL 3.3), or a missing graphics driver.\nSee startup.log for details.", "OpenGL コンテキストを作成できません：\n{}\n\nよくある原因：仮想マシン/リモートデスクトップで Microsoft 基本ディスプレイアダプターのみ（OpenGL 3.3 なし）、またはグラフィックスドライバー未インストール。\n詳細は startup.log を参照してください。", "OpenGL 컨텍스트를 만들 수 없습니다:\n{}\n\n흔한 원인: 가상 머신/원격 데스크톱에 Microsoft 기본 디스플레이 어댑터만 있음(OpenGL 3.3 없음) 또는 그래픽 드라이버 미설치.\n자세한 내용은 startup.log를 확인하세요.", "Impossible de créer un contexte OpenGL :\n{}\n\nCauses fréquentes : machine virtuelle ou bureau à distance avec seulement l'adaptateur d'affichage de base Microsoft (pas d'OpenGL 3.3), ou pilote graphique absent.\nVoir startup.log pour plus de détails.", "Не удалось создать контекст OpenGL:\n{}\n\nЧастые причины: виртуальная машина или удалённый рабочий стол только с базовым адаптером дисплея Microsoft (без OpenGL 3.3) либо не установлен драйвер видеокарты.\nПодробности в startup.log."),
    // ── 新建项默认文案 ──────────────────────────────────────────────────
    e!("新盒子", "New box", "新規ボックス", "새 박스", "Nouvelle boîte", "Новый блок"),
    e!("倒计时", "Countdown", "カウントダウン", "카운트다운", "Compte à rebours", "Таймер"),
    e!("倒计时结束", "Countdown finished", "カウントダウン終了", "카운트다운 종료", "Compte à rebours terminé", "Таймер завершён"),
    e!("{} 个倒计时结束", "{} countdowns finished", "{} 個のカウントダウンが終了", "{}개의 카운트다운 종료", "{} comptes à rebours terminés", "{} таймеров завершено"),
    e!("我在这儿。", "I'm here.", "ここにいるよ。", "여기 있어요.", "Je suis là.", "Я здесь."),
    e!("要不要先处理一件小事？", "How about one small task first?", "まず小さなことを一つどう？", "작은 일 하나 먼저 해 볼까요?", "Et si on réglait une petite chose d'abord ?", "Может, сначала одно небольшое дело?"),
    e!("记得喝水。", "Remember to drink water.", "水分補給を忘れずに。", "물 마시는 것 잊지 마세요.", "Pensez à boire de l'eau.", "Не забудьте попить воды."),
    e!("今天也在陪着你。", "I'm here with you today too.", "今日もそばにいるよ。", "오늘도 함께 있어요.", "Je suis là avec vous aujourd'hui aussi.", "Я и сегодня рядом."),
    e!("配置文件解析失败：{}", "Failed to parse the config file: {}", "設定ファイルの解析に失敗：{}", "설정 파일 구문 분석 실패: {}", "Échec de l'analyse du fichier de configuration : {}", "Не удалось разобрать файл конфигурации: {}"),
    e!("读取配置文件失败：{}", "Failed to read the config file: {}", "設定ファイルの読み込みに失敗：{}", "설정 파일 읽기 실패: {}", "Échec de la lecture du fichier de configuration : {}", "Не удалось прочитать файл конфигурации: {}"),
    // ── 启动台空状态 / 操作提示 ─────────────────────────────────────────
    e!("{} 项   ↑↓←→ 选择   PageUp/PageDown·滚轮翻页   Enter 打开   Esc 退出", "{} items   ↑↓←→ select   PageUp/PageDown · wheel to page   Enter to open   Esc to exit", "{} 項目   ↑↓←→ 選択   PageUp/PageDown・ホイールでページ送り   Enter で開く   Esc で終了", "{}개 항목   ↑↓←→ 선택   PageUp/PageDown·휠로 페이지 이동   Enter 열기   Esc 종료", "{} éléments   ↑↓←→ sélectionner   PageUp/PageDown · molette pour paginer   Enter pour ouvrir   Esc pour quitter", "{} шт.   ↑↓←→ выбор   PageUp/PageDown · колесо для прокрутки   Enter — открыть   Esc — выход"),
    e!("未找到匹配的应用", "No matching apps found", "一致するアプリが見つかりません", "일치하는 앱을 찾지 못했습니다", "Aucune application correspondante", "Подходящих приложений не найдено"),
    e!("试试全拼、首字母或英文名", "Try full pinyin, initials, or the English name", "全拼・頭文字・英語名をお試しください", "전체 병음, 첫 글자 또는 영어 이름을 사용해 보세요", "Essayez le pinyin complet, les initiales ou le nom anglais", "Попробуйте полный пиньинь, инициалы или английское имя"),
    // ── 文件操作错误 ────────────────────────────────────────────────────
    e!("找不到文件：{}", "File not found: {}", "ファイルが見つかりません：{}", "파일을 찾을 수 없습니다: {}", "Fichier introuvable : {}", "Файл не найден: {}"),
    e!("复制校验失败：{}", "Copy verification failed: {}", "コピーの検証に失敗：{}", "복사 검증 실패: {}", "Échec de la vérification de la copie : {}", "Проверка копии не удалась: {}"),
    e!("删除（移到回收站）", "Delete (move to Recycle Bin)", "削除（ごみ箱へ移動）", "삭제 (휴지통으로 이동)", "Supprimer (vers la corbeille)", "Удалить (в корзину)"),
    e!("启用棋盘摆放", "Enable free placement", "自由配置を有効化", "자유 배치 사용", "Activer le placement libre", "Включить свободное размещение"),
    e!("网址快捷方式里没有 URL 字段", "The URL shortcut has no URL field", "URL ショートカットに URL フィールドがありません", "URL 바로 가기에 URL 필드가 없습니다", "Le raccourci URL n'a pas de champ URL", "В URL-ярлыке нет поля URL"),
    e!("无法读取网址快捷方式：{}", "Cannot read the URL shortcut: {}", "URL ショートカットを読み取れません：{}", "URL 바로 가기를 읽을 수 없습니다: {}", "Impossible de lire le raccourci URL : {}", "Не удалось прочитать URL-ярлык: {}"),
];

#[cfg(test)]
mod tests {
    use super::super::Lang;
    use super::{lookup, ENTRIES};

    #[test]
    fn no_duplicate_keys() {
        let mut keys: Vec<&str> = ENTRIES.iter().map(|e| e.zh).collect();
        keys.sort_unstable();
        for pair in keys.windows(2) {
            assert_ne!(pair[0], pair[1], "重复的译文键: {}", pair[0]);
        }
    }

    #[test]
    fn every_language_has_text() {
        for entry in ENTRIES {
            assert!(!entry.en.is_empty(), "缺少英文: {}", entry.zh);
            assert!(!entry.ja.is_empty(), "缺少日文: {}", entry.zh);
            assert!(!entry.ko.is_empty(), "缺少韩文: {}", entry.zh);
            assert!(!entry.fr.is_empty(), "缺少法文: {}", entry.zh);
            assert!(!entry.ru.is_empty(), "缺少俄文: {}", entry.zh);
        }
    }

    #[test]
    fn placeholder_count_matches_source() {
        for entry in ENTRIES {
            let n = entry.zh.matches("{}").count();
            for (name, text) in [
                ("en", entry.en),
                ("ja", entry.ja),
                ("ko", entry.ko),
                ("fr", entry.fr),
                ("ru", entry.ru),
            ] {
                assert_eq!(
                    text.matches("{}").count(),
                    n,
                    "{name} 占位符数量不一致: {}",
                    entry.zh
                );
            }
        }
    }

    #[test]
    fn lookup_returns_translation() {
        assert_eq!(lookup(Lang::En, "设置"), Some("Settings"));
        assert_eq!(lookup(Lang::Ja, "设置"), Some("設定"));
        assert_eq!(lookup(Lang::Ru, "设置"), Some("Настройки"));
        assert_eq!(lookup(Lang::En, "不存在的键"), None);
    }
}
