// Vue d'ensemble de Dot, en plugin Hyprland : les bureaux de l'écran en grille, chacun en image vivante.
// L'écran actuel rétrécit jusqu'à sa carte, les autres arrivent l'un après l'autre ; celui qu'on choisit
// grandit jusqu'à remplir l'écran. Cliquer une fenêtre la met au premier plan, le clic du milieu la ferme.
//
// Écrit pour Hyprland 0.57 d'après hyprexpo (hyprland-plugins, BSD-3-Clause, © Hypr Development, voir LICENSE-hyprexpo), retiré du dépôt
// officiel en mai 2026. Les bureaux se dessinent comme pour la capture par bureau du protocole
// hyprland-workspace-image-capture : renderWorkspace(…, eSceneMode::WORKSPACE_WITH_SHELL).
//
// Appel : hl.plugin.dot.overview("toggle" | "open" | "close").
#define WLR_USE_UNSTABLE

#include <algorithm>
#include <dlfcn.h>
#include <linux/input-event-codes.h>
#include <chrono>
#include <cmath>
#include <optional>
#include <string>
#include <vector>

#include <hyprland/src/plugins/PluginAPI.hpp>
#include <hyprland/src/Compositor.hpp>
#include <hyprland/src/config/shared/actions/ConfigActions.hpp>
#include <hyprland/src/desktop/state/FocusState.hpp>
#include <hyprland/src/desktop/state/WindowState.hpp>
#include <hyprland/src/desktop/view/GlobalViewMethods.hpp>
#include <hyprland/src/desktop/view/WLSurface.hpp>
#include <hyprland/src/desktop/view/window/Window.hpp>
#include <hyprland/src/protocols/core/Compositor.hpp>
#include <hyprland/src/event/EventBus.hpp>
#include <hyprland/src/helpers/cm/ColorManagement.hpp>
#include <hyprland/src/helpers/time/Time.hpp>
#include <hyprland/src/managers/SeatManager.hpp>
#include <hyprland/src/managers/SessionLockManager.hpp>
#include <hyprland/src/managers/input/InputManager.hpp>
#include <hyprland/src/managers/eventLoop/EventLoopManager.hpp>
#include <hyprland/src/output/Monitor.hpp>
#include <hyprland/src/pointer/cursor/CursorShapeOverrideController.hpp>
#include <hyprland/src/render/Context.hpp>
#include <hyprland/src/render/Framebuffer.hpp>
#include <hyprland/src/render/Renderer.hpp>
#include <hyprland/src/render/SceneResources.hpp>
#include <hyprland/src/render/Texture.hpp>
#include <hyprland/src/render/pass/ClearPassElement.hpp>
#include <hyprland/src/render/pass/PassElement.hpp>
#include <hyprland/src/render/pass/RectPassElement.hpp>
#include <hyprland/src/render/pass/TexPassElement.hpp>
#include <hyprland/src/render/scene/SceneSelection.hpp>
#include <hyprland/src/state/WorkspaceState.hpp>
#include <hyprland/src/workspace/HLWorkspace.hpp>

#include <lua.hpp>

inline HANDLE PHANDLE = nullptr;

APICALL EXPORT std::string PLUGIN_API_VERSION() {
    return HYPRLAND_API_VERSION;
}

// ── Ce que le moteur de rendu garde pour lui ─────────────────────────────────────────────────────────

// beginRender et renderWorkspace sont protégés : une classe dérivée les rend accessibles, sans #define.
struct SRendererAccess : Render::IHyprRenderer {
    using Render::IHyprRenderer::beginRender;
    using Render::IHyprRenderer::renderWorkspace;
};
using BeginFn = bool (Render::IHyprRenderer::*)(PHLMONITOR, CRegion&, Render::eRenderMode, SP<IHLBuffer>, SP<Render::IFramebuffer>, bool, const Render::SRenderOptions&,
                                                std::optional<Monitor::CDamageRing::CTransaction>*);
using SceneFn = void (Render::IHyprRenderer::*)(Render::CRenderContext&, PHLWORKSPACE, const Time::steady_tp&, Render::eSceneMode);
static const BeginFn BEGIN_RENDER = &SRendererAccess::beginRender;
static const SceneFn RENDER_SCENE = static_cast<SceneFn>(&SRendererAccess::renderWorkspace);

typedef void (*origRenderWorkspace)(void*, Render::CRenderContext&, PHLMONITOR, PHLWORKSPACE, const Time::steady_tp&, const CBox&);
static CFunctionHook* g_renderHook = nullptr;

// ── Le style de Dot (ui/common.slint) ────────────────────────────────────────────────────────────────

static const CHyprColor FG    = CHyprColor{0xF2 / 255.0, 0xF2 / 255.0, 0xF2 / 255.0, 1.0};
static const CHyprColor DIM   = CHyprColor{0x8C / 255.0, 0x8C / 255.0, 0x90 / 255.0, 1.0};
static const CHyprColor LINE  = CHyprColor{0x23 / 255.0, 0x23 / 255.0, 0x26 / 255.0, 1.0};
static const CHyprColor FAINT = CHyprColor{0x47 / 255.0, 0x47 / 255.0, 0x4B / 255.0, 1.0};
constexpr double        GAP = 28, LABEL = 30, RADIUS = 18, MED = 300, SLOW = 460;

// cubic-bezier(0.05, 0.7, 0.1, 1), l'arrivée « emphasized » de toutes les animations de Dot.
static double ease(double t) {
    t = std::clamp(t, 0.0, 1.0);
    double a = 0, b = 1, u = t;
    for (int i = 0; i < 18; i++) {
        u              = (a + b) / 2;
        const double x = 3 * u * (1 - u) * (1 - u) * 0.05 + 3 * u * u * (1 - u) * 0.1 + u * u * u;
        (x < t ? a : b) = u;
    }
    return 3 * u * (1 - u) * (1 - u) * 0.7 + 3 * u * u * (1 - u) + u * u * u;
}

static double msSince(const Time::steady_tp& t) {
    return std::chrono::duration<double, std::milli>(Time::steadyNow() - t).count();
}

// ── La vue d'ensemble ────────────────────────────────────────────────────────────────────────────────

class COverview {
  public:
    struct SCard {
        PHLWORKSPACEREF          ws; // vide : la carte « nouveau bureau »
        std::string              name;
        bool                     current = false;
        SP<Render::IFramebuffer> fb;
        SP<Render::CSceneResources> scene;
        SP<Render::ITexture>     label;
        CBox                     rest; // sa place dans la grille, en points
        CBox                     now;  // sa place à cette image (animation comprise)
        double                   alpha = 0, radius = RADIUS;
    };

    PHLMONITORREF      m_monitor;
    std::vector<SCard> m_cards;
    bool               m_closing = false;
    bool               m_rendering = false; // nos propres images de bureaux : pas d'interception
    int                m_hero    = -1;      // la carte qui part du plein écran ou y retourne
    int                m_hovered = -1;
    PHLWINDOWREF       m_hoveredWindow;
    Time::steady_tp    m_start;
    Time::steady_tp    m_lastThumbs;
    double             m_closeFrom = 1; // la progression au moment de fermer

    explicit COverview(PHLMONITOR monitor) : m_monitor(monitor), m_start(Time::steadyNow()) {
        const auto ACTIVE = monitor->m_activeWorkspace;
        std::vector<PHLWORKSPACE> spaces;
        for (const auto& ws : State::Workspace::state()->workspaces()) {
            const auto W = ws.lock();
            if (W && W->numberedID().value_or(0) > 0 && W->m_monitor.lock() == monitor)
                spaces.push_back(W);
        }
        std::ranges::sort(spaces, {}, [](const auto& w) { return w->numberedID().value_or(0); }); // les bureaux nommés n'ont pas de numéro : pas de carte
        for (const auto& ws : spaces) {
            std::string name = ws->displayName();
            std::ranges::transform(name, name.begin(), ::toupper);
            m_cards.push_back({.ws = ws, .name = name, .current = ws == ACTIVE});
            if (ws == ACTIVE)
                m_hero = m_cards.size() - 1;
        }
        m_cards.push_back({.name = "NEW"});
        if (m_hero < 0)
            m_hero = 0;

        layout();
        for (auto& c : m_cards) {
            c.label = g_pHyprRenderer->renderText(c.name, c.current ? FG : DIM, std::round(10 * monitor->m_scale), false, "Geist Mono", 0, 400);
            renderThumb(c);
        }
        m_lastThumbs = Time::steadyNow();
        Pointer::Cursor::overrideController->setOverride("left_ptr", Pointer::Cursor::CURSOR_OVERRIDE_SPECIAL_ACTION);
        damage();
    }

    ~COverview() {
        Pointer::Cursor::overrideController->unsetOverride(Pointer::Cursor::CURSOR_OVERRIDE_SPECIAL_ACTION);
        if (const auto MON = m_monitor.lock())
            g_pHyprRenderer->damageMonitor(MON);
    }

    // La grille, comme ui/overview.slint : 2, 3 ou 4 colonnes, des cartes de 620 points au plus.
    void layout() {
        const auto MON  = m_monitor.lock();
        const auto SIZE = MON->m_size;
        const int  N    = m_cards.size();
        const int  COLS = N <= 4 ? 2 : N <= 9 ? 3 : 4;
        const int  ROWS = (N + COLS - 1) / COLS;
        const double CW = std::min(620.0, (SIZE.x * 0.86 - (COLS - 1) * GAP) / COLS);
        const double CH = CW * SIZE.y / SIZE.x;
        const double GW = COLS * CW + (COLS - 1) * GAP;
        const double GH = ROWS * (CH + LABEL) + (ROWS - 1) * GAP;
        for (int i = 0; i < N; i++)
            m_cards[i].rest = {(SIZE.x - GW) / 2 + (i % COLS) * (CW + GAP), (SIZE.y - GH) / 2 + (i / COLS) * (CH + LABEL + GAP), CW, CH};
    }

    // L'image d'un bureau, à la taille de l'écran, comme une capture par bureau.
    void renderThumb(SCard& c) {
        const auto MON = m_monitor.lock();
        const auto WS  = c.ws.lock();
        if (!MON || !WS || g_pHyprRenderer->context().active())
            return;
        const auto PX = MON->m_transformedSize;
        if (!c.fb)
            c.fb = g_pHyprRenderer->createFB("dot overview");
        if (!c.fb->isAllocated() || c.fb->m_size != PX) {
            if (!c.fb->alloc(PX.x, PX.y, DRM_FORMAT_ARGB8888))
                return;
            c.fb->setImageDescription(NColorManagement::DEFAULT_SRGB_IMAGE_DESCRIPTION);
        }
        if (!c.scene)
            c.scene = makeShared<Render::CSceneResources>(g_pHyprRenderer->createFB("dot overview blur"),
                                                          Render::SSceneBufferDescription{.format           = DRM_FORMAT_ARGB8888,
                                                                                          .imageDescription = NColorManagement::DEFAULT_SRGB_IMAGE_DESCRIPTION});
        CRegion                damage{0, 0, (int)PX.x, (int)PX.y};
        Render::SRenderOptions options;
        options.sceneResources = c.scene;
        m_rendering            = true;
        const bool STARTED     = (g_pHyprRenderer.get()->*BEGIN_RENDER)(MON, damage, Render::RENDER_MODE_FULL_FAKE, nullptr, c.fb, true, options, nullptr);
        if (STARTED) {
            auto& ctx                  = g_pHyprRenderer->context();
            ctx.m_blockSurfaceFeedback = true;
            g_pHyprRenderer->draw(ctx, CClearPassElement::SClearData{CHyprColor{0, 0, 0, 1}});
            g_pHyprRenderer->startRenderPass(ctx);
            (g_pHyprRenderer.get()->*RENDER_SCENE)(ctx, WS, Time::steadyNow(), Render::eSceneMode::WORKSPACE_WITH_SHELL);
            g_pHyprRenderer->endRender();
        }
        m_rendering = false;
    }

    // Avant chaque image de l'écran : les bureaux se rafraîchissent 30 fois par seconde, et les fenêtres
    // des bureaux cachés reçoivent leurs « frame » pour continuer à se dessiner (vidéos, terminaux…).
    void preRender() {
        if (msSince(m_lastThumbs) >= 33) {
            m_lastThumbs = Time::steadyNow();
            const auto MON = m_monitor.lock();
            for (auto& c : m_cards) {
                renderThumb(c);
                if (const auto WS = c.ws.lock(); WS && MON && WS != MON->m_activeWorkspace)
                    wake(WS);
            }
        }
        step();
        // Pendant l'animation, une image par rafraîchissement de l'écran ; ensuite le tic à 30 Hz suffit.
        if (m_closing || msSince(m_start) < SLOW + 60 + 35 * m_cards.size() + MED)
            damage();
    }

    // Comme sendFrameEventsToWorkspace, sans sa vérification d'opacité : un bureau caché est transparent
    // à ses yeux, et ses fenêtres ne recevraient jamais leur signal pour redessiner.
    static void wake(const PHLWORKSPACE& ws) {
        const auto NOW = Time::steadyNow();
        for (const auto& view : Desktop::View::getViewsForWorkspace(ws))
            if (view && view->mapped() && view->resource())
                view->resource()->frame(NOW);
    }

    double progress(int i) const {
        const double T = msSince(m_start);
        if (m_closing)
            return m_closeFrom * (1 - ease(T / (i == m_hero ? SLOW : MED)));
        return ease((T - (i == m_hero ? 0 : 60 + i * 35)) / (i == m_hero ? SLOW : MED));
    }

    // Les places à cette image. Le héros va du plein écran à sa carte ; les autres grandissent de 90 %.
    void step() {
        const auto MON  = m_monitor.lock();
        const auto SIZE = MON->m_size;
        for (int i = 0; i < (int)m_cards.size(); i++) {
            auto&        c = m_cards[i];
            const double P = progress(i);
            if (i == m_hero) {
                const double FULL = SIZE.x / c.rest.w, S = FULL + (1 - FULL) * P;
                const double W = c.rest.w * S, H = c.rest.h * S;
                const double X = (c.rest.x + c.rest.w / 2) * P + SIZE.x / 2 * (1 - P) - W / 2;
                const double Y = (c.rest.y + c.rest.h / 2) * P + SIZE.y / 2 * (1 - P) - H / 2;
                c.now = {X, Y, W, H}, c.alpha = 1, c.radius = RADIUS * P;
            } else {
                const double S = 0.9 + 0.1 * P, W = c.rest.w * S, H = c.rest.h * S;
                c.now = {c.rest.x + (c.rest.w - W) / 2, c.rest.y + (c.rest.h - H) / 2 + 24 * (1 - P), W, H}, c.alpha = P, c.radius = RADIUS;
            }
        }
        if (m_closing && msSince(m_start) > SLOW + 20)
            g_pEventLoopManager->doLater([] { destroy(); });
    }

    void damage() {
        if (const auto MON = m_monitor.lock())
            g_pHyprRenderer->damageMonitor(MON);
    }

    static void destroy();

    // Ce qu'on dessine, en pixels de l'écran.
    std::vector<UP<IPassElement>> elements() {
        std::vector<UP<IPassElement>> out;
        const auto                    MON = m_monitor.lock();
        if (!MON)
            return out;
        const double K  = MON->m_scale;
        const auto   px = [K](const CBox& b) { return CBox{b.x * K, b.y * K, b.w * K, b.h * K}.round(); };
        const double BG = m_closing ? m_closeFrom * (1 - ease(msSince(m_start) / MED)) : ease(msSince(m_start) / MED);

        // Le fond : l'écran d'avant, presque noir. Au départ le héros le couvre entièrement.
        for (const auto& c : m_cards)
            if (c.current && c.fb && c.fb->isAllocated())
                out.emplace_back(makeUnique<CTexPassElement>(CTexPassElement::SRenderData{.tex = c.fb->getTexture(), .box = {{0, 0}, MON->m_transformedSize}}));
        out.emplace_back(makeUnique<CRectPassElement>(CRectPassElement::SRectData{.box = {{0, 0}, MON->m_transformedSize}, .color = CHyprColor{0, 0, 0, 0.94 * BG}}));

        for (int pass = 0; pass < 2; pass++) // le héros en dernier, par-dessus les autres
            for (int i = 0; i < (int)m_cards.size(); i++) {
                if ((i == m_hero) != (pass == 1))
                    continue;
                const auto& c = m_cards[i];
                if (c.alpha <= 0.01)
                    continue;
                const double P    = progress(i);
                const bool   HERO = i == m_hero;
                const CBox   BOX  = px(c.now);
                const int    R    = std::round(c.radius * K);
                // Le cadre : 2 points autour du bureau actuel, 1 autour des autres ; aucun au plein écran.
                if (!(HERO && P < 0.5)) {
                    const double BW = (c.current ? 2 : 1) * K;
                    out.emplace_back(makeUnique<CRectPassElement>(CRectPassElement::SRectData{
                        .box = BOX.copy().expand(BW), .color = (c.current ? FG : LINE).modifyA(c.alpha), .round = (int)std::round(R + BW)}));
                }
                if (c.fb && c.fb->isAllocated() && !c.ws.expired())
                    out.emplace_back(makeUnique<CTexPassElement>(CTexPassElement::SRenderData{.tex = c.fb->getTexture(), .box = BOX, .a = (float)c.alpha, .round = R}));
                else { // « nouveau » : un creux et un plus
                    out.emplace_back(makeUnique<CRectPassElement>(CRectPassElement::SRectData{.box = BOX, .color = CHyprColor{0, 0, 0, c.alpha}, .round = R}));
                    const double ARM = 17 * K, T = std::max(1.0, 1.5 * K);
                    const auto   MID = BOX.middle();
                    const auto   COL = FAINT.modifyA(c.alpha);
                    out.emplace_back(makeUnique<CRectPassElement>(CRectPassElement::SRectData{.box = CBox{MID.x - ARM, MID.y - T / 2, ARM * 2, T}.round(), .color = COL}));
                    out.emplace_back(makeUnique<CRectPassElement>(CRectPassElement::SRectData{.box = CBox{MID.x - T / 2, MID.y - ARM, T, ARM * 2}.round(), .color = COL}));
                }
                // La fenêtre sous la souris s'éclaire.
                if (i == m_hovered && !m_closing)
                    if (const auto W = m_hoveredWindow.lock(); W && W->m_workspace == c.ws.lock())
                        if (const auto R2 = windowBox(c, W))
                            out.emplace_back(makeUnique<CRectPassElement>(CRectPassElement::SRectData{.box = px(*R2), .color = FG.modifyA(0.16 * c.alpha), .round = (int)(8 * K)}));
                // Le nom, sous la carte.
                if (c.label && P > 0.01) {
                    const auto SZ = c.label->m_size;
                    const CBox LB = CBox{BOX.x + (BOX.w - SZ.x) / 2, BOX.y + BOX.h + 10 * K, SZ.x, SZ.y}.round();
                    out.emplace_back(makeUnique<CTexPassElement>(CTexPassElement::SRenderData{.tex = c.label, .box = LB, .a = (float)P}));
                }
            }
        return out;
    }

    // ── La souris et le clavier ──

    Vector2D mouse() const {
        const auto MON = m_monitor.lock();
        return g_pInputManager->getMouseCoordsInternal() - (MON ? MON->m_position : Vector2D{});
    }

    int cardAt(const Vector2D& p) const {
        for (int i = 0; i < (int)m_cards.size(); i++)
            if (m_cards[i].alpha > 0.5 && m_cards[i].now.containsPoint(p))
                return i;
        return -1;
    }

    // La place d'une fenêtre dans une carte, en points de l'écran.
    std::optional<CBox> windowBox(const SCard& c, const PHLWINDOW& w) const {
        const auto MON = m_monitor.lock();
        if (!MON)
            return std::nullopt;
        const auto POS  = w->position(Desktop::View::IGeometric::GEOMETRIC_CURRENT) - MON->m_position;
        const auto SIZE = w->size(Desktop::View::IGeometric::GEOMETRIC_CURRENT);
        const auto K    = c.now.w / MON->m_size.x;
        return CBox{c.now.x + POS.x * K, c.now.y + POS.y * K, SIZE.x * K, SIZE.y * K};
    }

    // La fenêtre visible sous ce point d'une carte : les flottantes d'abord, puis du dessus vers le dessous.
    PHLWINDOW windowAt(const SCard& c, const Vector2D& p) const {
        const auto WS = c.ws.lock();
        if (!WS)
            return nullptr;
        const auto& ALL = Desktop::windowState()->windows();
        for (bool floating : {true, false})
            for (auto it = ALL.rbegin(); it != ALL.rend(); ++it) {
                const auto& w = *it;
                if (!w || w->m_workspace != WS || !w->mapped() || w->isHidden() || w->isFloating() != floating)
                    continue;
                if (const auto B = windowBox(c, w); B && B->containsPoint(p))
                    return w;
            }
        return nullptr;
    }

    void onMove() {
        const auto P    = mouse();
        const int  CARD = cardAt(P);
        const auto WIN  = CARD >= 0 ? windowAt(m_cards[CARD], P) : nullptr;
        if (CARD != m_hovered || WIN != m_hoveredWindow.lock())
            damage();
        m_hovered       = CARD;
        m_hoveredWindow = WIN;
    }

    // Ferme : `choice` est la carte choisie (elle grandit, puis on y est), -1 aucune.
    void close(int choice) {
        if (m_closing)
            return;
        double from = 1;
        for (int i = 0; i < (int)m_cards.size(); i++)
            from = std::min(from, progress(i) + 0.0001);
        const auto MON = m_monitor.lock();
        if (choice >= 0 && choice < (int)m_cards.size()) {
            m_hero = choice;
            if (const auto WS = m_cards[choice].ws.lock()) {
                if (MON && WS != MON->m_activeWorkspace)
                    (void)Config::Actions::changeWorkspace(WS);
            } else
                (void)Config::Actions::changeWorkspace(std::string{"emptynm"});
        } else
            for (int i = 0; i < (int)m_cards.size(); i++)
                if (m_cards[i].current)
                    m_hero = i;
        m_closeFrom = std::clamp(from, 0.0, 1.0);
        m_closing   = true;
        m_start     = Time::steadyNow();
        damage();
    }

    void onClick(uint32_t button) {
        const auto P    = mouse();
        const int  CARD = cardAt(P);
        if (CARD < 0) {
            if (button == BTN_LEFT)
                close(-1);
            return;
        }
        const auto WIN = windowAt(m_cards[CARD], P);
        if (button == BTN_MIDDLE) {
            if (WIN)
                (void)Config::Actions::closeWindow(WIN);
            return;
        }
        if (button != BTN_LEFT)
            return;
        if (WIN) // d'abord la fenêtre : la mettre au premier plan change de bureau s'il le faut
            (void)Config::Actions::focus(WIN);
        close(CARD);
    }

    // Échap ferme, 1 à 9 vont au bureau de ce rang. Ce qui se tape avec Super, Ctrl ou Alt passe aux raccourcis.
    // Les chiffres : le symbole de la touche, ou la rangée du haut d'un vrai clavier (en AZERTY, « & é " … »).
    bool onKey(const IKeyboard::SKeyEvent& e) {
        if (g_pInputManager->getModsFromAllKBs() & (Input::HL_MODIFIER_META | Input::HL_MODIFIER_CTRL | Input::HL_MODIFIER_ALT))
            return false;
        if (e.state != WL_KEYBOARD_KEY_STATE_PRESSED)
            return true;
        const auto   KB  = g_pSeatManager->m_keyboard.lock();
        const auto   SYM = KB && KB->m_xkbState ? xkb_state_key_get_one_sym(KB->m_xkbState, e.keycode + 8) : XKB_KEY_NoSymbol;
        const bool   PHYSICAL = KB && !KB->isVirtual();
        int          digit    = -1;
        if (SYM >= XKB_KEY_1 && SYM <= XKB_KEY_9)
            digit = SYM - XKB_KEY_1;
        else if (PHYSICAL && e.keycode >= KEY_1 && e.keycode <= KEY_9)
            digit = e.keycode - KEY_1;
        if (SYM == XKB_KEY_Escape)
            close(-1);
        else if (digit >= 0 && digit < (int)m_cards.size() - 1)
            close(digit);
        return true;
    }
};

static std::unique_ptr<COverview> g_overview;

void COverview::destroy() {
    g_overview.reset();
}

// ── Ce que Hyprland appelle ──────────────────────────────────────────────────────────────────────────

class CDotOverviewElement : public IPassElement {
  public:
    std::vector<UP<IPassElement>> draw(Render::CRenderContext& ctx) override {
        return g_overview ? g_overview->elements() : std::vector<UP<IPassElement>>{};
    }
    bool needsLiveBlur(Render::CRenderContext& ctx) override {
        return false;
    }
    bool needsPrecomputeBlur(Render::CRenderContext& ctx) override {
        return false;
    }
    std::optional<CBox> boundingBox(Render::CRenderContext& ctx) override {
        if (!g_overview || g_overview->m_monitor.expired())
            return std::nullopt;
        return CBox{{}, g_overview->m_monitor->m_size};
    }
    CRegion opaqueRegion(Render::CRenderContext& ctx) override {
        if (!g_overview || g_overview->m_monitor.expired())
            return {};
        return CBox{{}, g_overview->m_monitor->m_size};
    }
    bool requiresFullDamage(Render::CRenderContext& ctx) override {
        return true;
    }
    const char* passName() override {
        return "CDotOverviewElement";
    }
    ePassElementType type() override {
        return EK_CUSTOM;
    }
};

// Le rendu du bureau de l'écran : remplacé par la vue d'ensemble tant qu'elle est ouverte.
static void hkRenderWorkspace(void* thisptr, Render::CRenderContext& ctx, PHLMONITOR monitor, PHLWORKSPACE workspace, const Time::steady_tp& now, const CBox& geometry) {
    const bool OURS = g_overview && !g_overview->m_rendering && g_overview->m_monitor == monitor && !g_pSessionLockManager->isSessionLocked();
    if (!OURS) {
        ((origRenderWorkspace)g_renderHook->m_original)(thisptr, ctx, monitor, workspace, now, geometry);
        if (g_overview && g_pSessionLockManager->isSessionLocked())
            g_pEventLoopManager->doLater([] { COverview::destroy(); });
        return;
    }
    Render::IHyprRenderer::addPassElement(ctx, makeUnique<CDotOverviewElement>());
}

static std::string open(const std::string& what) {
    if (what == "close" || what == "off") {
        if (g_overview)
            g_overview->close(-1);
        return "";
    }
    if (g_overview) {
        if (what == "toggle")
            g_overview->close(-1);
        return "";
    }
    const auto MON = Desktop::focusState()->monitor();
    if (!MON || !MON->m_activeWorkspace || g_pSessionLockManager->isSessionLocked())
        return "no monitor";
    g_overview = std::make_unique<COverview>(MON);
    return "";
}

static int luaOverview(lua_State* L) {
    const auto ERR = open(luaL_optstring(L, 1, "toggle"));
    if (!ERR.empty())
        return luaL_error(L, "%s", ERR.c_str());
    return 0;
}

static struct {
    CHyprSignalListener checks, pre, move, button, axis, key, monitorGone;
    wl_event_source*    tick = nullptr;
} g_hooks;

// Entre deux images, rien ne bouge : un tic à 30 Hz garde les bureaux vivants.
static int onTick(void*) {
    if (g_overview)
        g_overview->damage();
    wl_event_source_timer_update(g_hooks.tick, 33);
    return 0;
}

APICALL EXPORT PLUGIN_DESCRIPTION_INFO PLUGIN_INIT(HANDLE handle) {
    PHANDLE = handle;

    if (std::string{__hyprland_api_get_hash()} != std::string{__hyprland_api_get_client_hash()}) {
        HyprlandAPI::addNotification(PHANDLE, "[dot] overview: built for another Hyprland, rebuild it", CHyprColor{1.0, 0.2, 0.2, 1.0}, 8000);
        throw std::runtime_error("[dot] version mismatch");
    }

    // Pas findFunctionsByName : elle relit le binaire sur le disque, qui n'est plus là si Hyprland a été mis
    // à jour depuis le début de la session. C'est IHyprRenderer::renderWorkspace(…, const CBox&).
    if (void* fn = dlsym(RTLD_DEFAULT, "_ZN6Render13IHyprRenderer15renderWorkspaceERNS_14CRenderContextEN9Hyprutils6Memory14CSharedPointerIN7Monitor8CMonitorEEENS5_IN9Workspace12CHLWorkspaceEEERKNSt6chrono10time_pointINSC_3_V212steady_clockENSC_8durationIlSt5ratioILl1ELl1000000000EEEEEERKNS3_4Math4CBoxE"))
        g_renderHook = HyprlandAPI::createFunctionHook(PHANDLE, fn, (void*)hkRenderWorkspace);
    if (!g_renderHook || !g_renderHook->hook()) {
        HyprlandAPI::addNotification(PHANDLE, "[dot] overview: renderWorkspace not found", CHyprColor{1.0, 0.2, 0.2, 1.0}, 8000);
        throw std::runtime_error("[dot] no renderWorkspace");
    }

    // Une fenêtre opaque seule en plein écran va droit à l'écran, sans renderWorkspace : la vue serait
    // ouverte mais invisible. Hyprland refait ce choix à chaque image, juste avant cet événement.
    g_hooks.checks = Event::bus()->m_events.render.preChecks.listen([](PHLMONITOR m) {
        if (g_overview && g_overview->m_monitor == m)
            m->m_solitaryClient.reset();
    });
    g_hooks.pre = Event::bus()->m_events.render.pre.listen([](PHLMONITOR m) {
        if (g_overview && g_overview->m_monitor == m)
            g_overview->preRender();
    });
    g_hooks.move = Event::bus()->m_events.input.mouse.move.listen([](Vector2D, Event::SCallbackInfo& info) {
        if (!g_overview || g_overview->m_closing)
            return;
        info.cancelled = true;
        g_overview->onMove();
    });
    g_hooks.button = Event::bus()->m_events.input.mouse.button.listen([](IPointer::SButtonEvent e, Event::SCallbackInfo& info) {
        if (!g_overview)
            return;
        info.cancelled = true;
        if (e.state == WL_POINTER_BUTTON_STATE_PRESSED && !g_overview->m_closing)
            g_overview->onClick(e.button);
    });
    g_hooks.axis = Event::bus()->m_events.input.mouse.axis.listen([](IPointer::SAxisEvent, Event::SCallbackInfo& info) {
        if (g_overview)
            info.cancelled = true;
    });
    g_hooks.key = Event::bus()->m_events.input.keyboard.key.listen([](IKeyboard::SKeyEvent e, Event::SCallbackInfo& info) {
        if (g_overview && !g_overview->m_closing && g_overview->onKey(e))
            info.cancelled = true;
    });
    g_hooks.monitorGone = Event::bus()->m_events.monitor.removed.listen([](PHLMONITOR m) {
        if (g_overview && (g_overview->m_monitor.expired() || g_overview->m_monitor == m))
            g_pEventLoopManager->doLater([] { COverview::destroy(); });
    });

    g_hooks.tick = wl_event_loop_add_timer(g_pCompositor->m_wlEventLoop, onTick, nullptr);
    wl_event_source_timer_update(g_hooks.tick, 33);

    HyprlandAPI::addLuaFunction(PHANDLE, "dot", "overview", ::luaOverview);
    HyprlandAPI::addDispatcherV2(PHANDLE, "dot:overview", [](std::string arg) -> SDispatchResult {
        const auto ERR = open(arg.empty() ? "toggle" : arg);
        return ERR.empty() ? SDispatchResult{} : SDispatchResult{.success = false, .error = ERR};
    });

    return {"dot-overview", "Dot's workspace overview, with live workspaces", "vitrixxl", "1.0"};
}

APICALL EXPORT void PLUGIN_EXIT() {
    g_overview.reset();
    if (g_hooks.tick)
        wl_event_source_remove(g_hooks.tick);
    g_hooks = {};
}
