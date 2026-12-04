import {
  Button,
  Header,
  Menu,
  MenuItem,
  MenuSection,
  MenuTrigger,
  Popover,
  Text,
} from "react-aria-components";
import controls from "./controls.module.css";
import styles from "./ProfileMenu.module.css";

interface ProfileMenuProps {
  onOpenModelSettings?: () => void;
}

// Local writer menu: exposes model settings and a placeholder for future sign-in.
export function ProfileMenu({ onOpenModelSettings }: ProfileMenuProps) {
  return (
    <MenuTrigger>
      <Button
        className={`${controls.iconButton} ${styles.avatar}`}
        aria-label="Profile"
      >
        <span className={styles.initial} aria-hidden>
          W
        </span>
      </Button>
      <Popover className={styles.popover} placement="bottom end" offset={6}>
        <Menu
          className={styles.menu}
          aria-label="Profile"
          onAction={(key) => {
            if (key === "model-settings") {
              onOpenModelSettings?.();
            }
          }}
        >
          <MenuSection>
            <Header className={styles.sectionHeader}>Local writer</Header>
            {onOpenModelSettings ? (
              <MenuItem
                id="model-settings"
                className={styles.item}
                textValue="Model settings"
              >
                <Text slot="label" className={styles.label}>
                  Model settings
                </Text>
                <Text slot="description" className={styles.description}>
                  Choose local Ollama models
                </Text>
              </MenuItem>
            ) : null}
            <MenuItem className={styles.item} textValue="Sign in" isDisabled>
              <Text slot="label" className={styles.label}>
                Sign in
              </Text>
              <Text slot="description" className={styles.description}>
                Not needed on this computer
              </Text>
            </MenuItem>
          </MenuSection>
        </Menu>
      </Popover>
    </MenuTrigger>
  );
}
