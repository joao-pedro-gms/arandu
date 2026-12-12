# Política de Segurança

## Versões suportadas

| Versão | Suporte |
|---|---|
| Última release (0.x mais recente) | ✅ Recebe correções de segurança |
| Releases 0.x anteriores | ❌ Sem backport — atualize para receber correções |

## Reportando vulnerabilidades

**Não abra issue pública** para vulnerabilidades de segurança.

Reporte de forma privada via [GitHub Security Advisories](https://github.com/joao-pedro-gms/arandu/security/advisories/new)
ou por e-mail para **joaopedroguimaraes@protonmail.com** (a chave PGP pública será publicada nesta página; até lá, prefira o canal de advisories acima).

## O que esperar

- Confirmação de recebimento em até **3 dias úteis**
- Análise inicial e severidade (CVSS) em até **7 dias úteis**
- Correção priorizada conforme severidade:
  - **Crítica/Alta:** patch em até 30 dias
  - **Média:** próxima release planejada
  - **Baixa:** backlog público

- Pedimos janela de **divulgação coordenada**: até 90 dias para correção antes de qualquer divulgação pública (prazos menores para exploração ativa).
- Créditos ao reporter são dados com sua permissão na nota da release.

## Escopo

O Arandu é um gerenciador de arquivos local: não executa código remoto, não tem
servidor embutido e não coleta telemetria. Vulnerabilidades típicas de interesse:

- Exposição indevida de dados do usuário (leitura/escrita fora do permitido)
- Falhas no sandbox de plugins (quando a fase 3 existir)
- Dependências com CVEs (auditadas via cargo-deny)
- Crash reports: opt-in, salvos **apenas localmente** — nunca enviados
- Fora de escopo: problemas que exigem acesso local/físico ao dispositivo, engenharia social, ou indisponibilidade local (DoS restrito à máquina do usuário)
