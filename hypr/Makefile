# Le plugin d'aperçu des bureaux. `make` le compile pour le Hyprland installé (ses en-têtes : paquet hyprland).
# Il faut le recompiler à chaque mise à jour de Hyprland : sinon Hyprland refuse de le charger.
CXXFLAGS ?= -O2
CXXFLAGS += -shared -fPIC -std=c++2b -Wno-narrowing

dot-overview.so: overview.cpp
	$(CXX) $(CXXFLAGS) $(LDFLAGS) --no-gnu-unique $< -o $@ `pkg-config --cflags pixman-1 libdrm hyprland pangocairo libinput libudev wayland-server xkbcommon lua`

clean:
	rm -f dot-overview.so
