import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { vi } from "vitest";
import { Avatar, Badge, Button, ButtonGroup, CopyButton, Delta, GroupButton, Icon, IconButton, LegendItem, Select } from "@/design-system";
import colorsCss from "@/styles/tokens/colors.css?raw";

/** Contraste WCAG entre deux couleurs #rrggbb. */
function contrast(a: string, b: string): number {
  const lum = (hex: string) => {
    const [r, g, bl] = [1, 3, 5].map((i) => {
      const c = parseInt(hex.slice(i, i + 2), 16) / 255;
      return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * r! + 0.7152 * g! + 0.0722 * bl!;
  };
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);
  return (hi! + 0.05) / (lo! + 0.05);
}

describe("Icon", () => {
  it("rend un SVG masque aux lecteurs d'ecran sans aucune requete reseau", () => {
    const fetchSpy = vi.spyOn(globalThis, "fetch");
    const { container } = render(<Icon name="Calendar" size={20} />);
    const svg = container.querySelector("svg");
    expect(svg).not.toBeNull();
    expect(svg).toHaveAttribute("aria-hidden", "true");
    expect(svg).toHaveAttribute("width", "20");
    expect(fetchSpy).not.toHaveBeenCalled();
    fetchSpy.mockRestore();
  });
});

describe("Button", () => {
  it("expose le role bouton, le libelle et declenche onClick", () => {
    const onClick = vi.fn();
    render(<Button icon="Plus" onClick={onClick}>Ajouter</Button>);
    fireEvent.click(screen.getByRole("button", { name: "Ajouter" }));
    expect(onClick).toHaveBeenCalledTimes(1);
  });
  it("ne declenche pas onClick quand il est desactive", () => {
    const onClick = vi.fn();
    render(<Button disabled onClick={onClick}>Ajouter</Button>);
    fireEvent.click(screen.getByRole("button", { name: "Ajouter" }));
    expect(onClick).not.toHaveBeenCalled();
  });
  it("danger : jetons du thème, contraste AA (4,5:1) au moins", () => {
    render(<Button variant="danger">Révoquer</Button>);
    const style = screen.getByRole("button", { name: "Révoquer" }).style;
    expect(style.background).toBe("var(--red-600)");
    expect(style.color).toBe("var(--white)");
    const token = (name: string) => colorsCss.match(new RegExp(`--${name}:(#[0-9a-f]{6})`, "i"))![1]!;
    expect(contrast(token("red-600"), token("white"))).toBeGreaterThanOrEqual(4.5);
  });
});

describe("IconButton", () => {
  it("utilise label comme nom accessible", () => {
    render(<IconButton icon="X" label="Fermer" />);
    expect(screen.getByRole("button", { name: "Fermer" })).toBeInTheDocument();
  });
});

describe("GroupButton / ButtonGroup", () => {
  it("rend les boutons du groupe", () => {
    render(<ButtonGroup><GroupButton>Jour</GroupButton><GroupButton>Mois</GroupButton></ButtonGroup>);
    expect(screen.getAllByRole("button")).toHaveLength(2);
  });
});

describe("Badge, Delta, LegendItem", () => {
  it("affichent leur texte", () => {
    render(<><Badge tone="positive">Termine</Badge><Delta value="2,7 %" suffix="sur 30 jours" /><LegendItem label="CPU" /></>);
    expect(screen.getByText("Termine")).toBeInTheDocument();
    expect(screen.getByText("2,7 %")).toBeInTheDocument();
    expect(screen.getByText("sur 30 jours")).toBeInTheDocument();
    expect(screen.getByText("CPU")).toBeInTheDocument();
  });
});

describe("Avatar", () => {
  it("affiche les initiales AM sans src", () => {
    render(<Avatar name="Alex Martin" />);
    expect(screen.getByText("AM")).toBeInTheDocument();
  });
  it("affiche l'image quand src est fourni", () => {
    render(<Avatar name="Alex Martin" src="/a.png" />);
    expect(screen.getByRole("img", { name: "Alex Martin" })).toHaveAttribute("src", "/a.png");
  });
});

describe("CopyButton", () => {
  it("ecrit la valeur dans le presse-papiers", () => {
    const writeText = vi.fn().mockResolvedValue(undefined);
    Object.defineProperty(navigator, "clipboard", { value: { writeText }, configurable: true });
    render(<CopyButton value="secret-123" />);
    fireEvent.click(screen.getByRole("button", { name: "Copier" }));
    expect(writeText).toHaveBeenCalledWith("secret-123");
  });
});

describe("Select", () => {
  it("affiche la valeur courante dans un combobox", () => {
    render(<Select options={["7 jours", "30 jours"]} value="30 jours" />);
    expect(screen.getByRole("combobox")).toHaveTextContent("30 jours");
  });
  it("retombe sur la premiere option sans value", () => {
    render(<Select options={["7 jours", "30 jours"]} />);
    expect(screen.getByRole("combobox")).toHaveTextContent("7 jours");
  });
  it("ouvre la liste et remonte l'option choisie via onChange", async () => {
    const onChange = vi.fn();
    render(<Select options={["7 jours", "30 jours"]} value="7 jours" onChange={onChange} />);
    fireEvent.keyDown(screen.getByRole("combobox"), { key: "Enter" });
    const option = await screen.findByRole("option", { name: "30 jours" });
    fireEvent.click(option);
    await waitFor(() => expect(onChange).toHaveBeenCalledWith("30 jours"));
  });
  it("ne plante pas sans options", () => {
    render(<Select options={[]} />);
    expect(screen.getByRole("combobox")).toBeInTheDocument();
  });
  it("options enrichies : indication, badge aligne, action en police sans empattement", async () => {
    render(
      <Select
        mono
        ariaLabel="Service"
        items={[
          { value: "app", hint: "port 3000", badge: "Recommandé" },
          { value: "db", hint: "postgres" },
          { value: "x", label: "Autre…", action: true },
        ]}
        value="app"
      />,
    );
    const trigger = screen.getByRole("combobox", { name: "Service" });
    expect(trigger).toHaveTextContent("app");
    expect(trigger).toHaveTextContent("Recommandé");
    expect(trigger).not.toHaveTextContent("port 3000");
    fireEvent.keyDown(trigger, { key: "Enter" });
    const db = await screen.findByRole("option", { name: /^db/ });
    expect(db).toHaveTextContent("postgres");
    // Colonne de badge reservee meme sans badge : indications alignees.
    expect(db.querySelector("span[style*='min-width: 88px']")).not.toBeNull();
    expect(screen.getByRole("option", { name: "Autre…" }).style.font).toContain("var(--font-sans)");
    expect(db.style.font).toContain("var(--font-mono)");
  });
  it("sans valeur, affiche le texte d'attente", () => {
    render(<Select items={[{ value: "a" }]} placeholder="Choisir" ariaLabel="Liste" />);
    expect(screen.getByRole("combobox", { name: "Liste" })).toHaveTextContent("Choisir");
  });
  it("prend la hauteur 30 imposee par ButtonGroup", () => {
    render(<ButtonGroup><Select bare options={["7 jours"]} /></ButtonGroup>);
    expect(screen.getByRole("combobox")).toHaveStyle({ height: "30px" });
  });
});
